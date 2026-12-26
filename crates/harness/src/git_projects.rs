//! Project directories and SSHGit enrollment.
//!
//! Clone URLs are validated before Git starts. Git takes argument vectors
//! rather than a shell command. Hosts use SSH; phones use HTTPS and obtain
//! credentials from the controller secret store, not from project records.

use crate::board::{Board, BoardError, Project};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

// Serialize folder enrollment writes, including concurrent requests for an
// ancestor and its descendant.
#[cfg(target_os = "linux")]
static ENROLLMENT_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum FolderKind {
    Checkout,
    Plain,
}

#[derive(serde::Serialize)]
pub(crate) struct FolderEnrollment {
    kind: FolderKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    agents_md: Option<AgentsMd>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum AgentsMd {
    #[cfg(target_os = "linux")]
    Missing,
    #[cfg(target_os = "linux")]
    Existing,
}

#[cfg(target_os = "linux")]
const AGENTS_MD: &str = "AGENTS.md";
#[cfg(target_os = "linux")]
const STARTER_GUIDANCE: &str = "\
# Project guidance

- Read the project README if one is present.
- Find the build and test commands in the project documentation and configuration. Run the checks that apply to your change.
- Update this file when you verify lasting project guidance that is not already documented. Record the verified commands or link to the documents that maintain them.
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitProjectError {
    InvalidUrl(String),
    InvalidDirectory(String),
    Git(String),
    /// The operator stopped a clone in a terminal. The text says what stays.
    Interrupted(String),
}

/// One picker root and what the controller can do with it. `problem` is the
/// reason creation is unavailable, or an empty string.
#[derive(serde::Serialize)]
pub(crate) struct ProjectRootStatus {
    path: String,
    can_create: bool,
    can_import: bool,
    problem: String,
}

/// The outcome of creating a dedicated project folder. `Refused` means the
/// request or the root refuses creation; `Conflict` means a project folder
/// with that name already exists. No project row and no folder survive an
/// error.
#[derive(Debug)]
pub enum CreateProjectFolderError {
    Refused(String),
    Conflict(String),
}

impl std::fmt::Display for CreateProjectFolderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(message) | Self::Conflict(message) => f.write_str(message),
        }
    }
}
impl std::error::Error for CreateProjectFolderError {}

/// A plain collection root holds many project folders; it never becomes one
/// project's directory. Subfolders and Git checkouts keep their own flows.
const TOO_WIDE: &str =
    "This folder is a home folder, a mount root, or holds one. Select a project folder below it.";
const COLLECTION_ROOT_REFUSAL: &str = "This folder is a project collection root. A collection root stays a root for browsing and for creating new project folders; it never becomes one project's directory. Choose a subfolder or a Git checkout root.";

impl std::fmt::Display for GitProjectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidUrl(msg) => write!(f, "invalid SSH URL: {msg}"),
            Self::InvalidDirectory(msg) => write!(f, "invalid directory: {msg}"),
            Self::Git(msg) => write!(f, "git failed: {msg}"),
            Self::Interrupted(msg) => write!(f, "the clone was stopped. {msg}"),
        }
    }
}
impl std::error::Error for GitProjectError {}

/// Accept scp-style `git@host:path` and `ssh://host/path` only. Reject shell
/// metacharacters and embedded passwords before Git sees the URL.
pub fn validate_ssh_url(url: &str) -> Result<(), GitProjectError> {
    let url = url.trim();
    if url.is_empty() {
        return Err(GitProjectError::InvalidUrl("empty".to_string()));
    }
    let scp = url.starts_with("git@") && url.contains(':');
    let scheme = url.starts_with("ssh://") && url.len() > "ssh://".len();
    if !scp && !scheme {
        return Err(GitProjectError::InvalidUrl(
            "expected git@host:path or ssh://host/path".to_string(),
        ));
    }
    let forbidden = [
        ' ', '\t', '\n', '\r', ';', '|', '&', '$', '`', '\'', '"', '\\',
    ];
    if url.chars().any(|c| forbidden.contains(&c)) {
        return Err(GitProjectError::InvalidUrl(
            "contains whitespace or shell metacharacters".to_string(),
        ));
    }
    if let Some((userinfo, _)) = url.split_once('@') {
        let userinfo = userinfo.rsplit("//").next().unwrap_or(userinfo);
        if userinfo.contains(':') {
            return Err(GitProjectError::InvalidUrl(
                "embedded credentials are not allowed".to_string(),
            ));
        }
    }
    Ok(())
}

fn run_git(args: &[&str], dir: Option<&Path>) -> Result<String, GitProjectError> {
    let mut command = std::process::Command::new("git");
    command.args(args);
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    let out = command
        .output()
        .map_err(|e| GitProjectError::Git(e.to_string()))?;
    if !out.status.success() {
        return Err(GitProjectError::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(crate) fn phone_endpoint(input: &str) -> Result<url::Url, String> {
    let url = url::Url::parse(input).map_err(|_| "Enter an HTTPS Git URL.")?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() == "/"
    {
        return Err("Enter an HTTPS Git URL without credentials, a query, or a fragment.".into());
    }
    Ok(url)
}

impl crate::controller::Controller {
    pub(crate) fn folder_enrollment(&self, path: &str) -> Result<FolderEnrollment, String> {
        let folder = self.explorer.browse_path(path).map_err(|e| e.to_string())?;
        #[cfg(target_os = "linux")]
        if !self.on_phone() {
            if let Ok(pinned) = PinnedFolder::open(path, &folder) {
                let (kind, is_checkout_root) = folder_kind_at(&folder, &pinned.proc_path())?;
                // A plain collection root is never initialized as a project.
                // `folder` is canonical, so a canonical alias of the root is
                // refused as well.
                if kind == FolderKind::Plain && self.is_collection_root(&folder) {
                    return Err(COLLECTION_ROOT_REFUSAL.to_string());
                }
                let mut agents_md = None;
                if (kind == FolderKind::Plain || is_checkout_root)
                    && pinned.verify_guidance_ancestors().is_ok()
                {
                    agents_md = match pinned.guidance_exists() {
                        Ok(true) => Some(AgentsMd::Existing),
                        Ok(false)
                            if pinned.entry_exists("CLAUDE.md") == Ok(false)
                                && pinned.check_write().is_ok()
                                && pinned.guidance_key().is_ok_and(|key| {
                                    self.effects.get(&key).is_ok_and(|record| record.is_none())
                                }) =>
                        {
                            Some(AgentsMd::Missing)
                        }
                        _ => None,
                    };
                }
                return Ok(FolderEnrollment { kind, agents_md });
            }
        }
        let (kind, _) = folder_kind_at(&folder, &folder)?;
        if kind == FolderKind::Plain && self.is_collection_root(&folder) {
            return Err(COLLECTION_ROOT_REFUSAL.to_string());
        }
        Ok(FolderEnrollment {
            kind,
            agents_md: None,
        })
    }

    /// What the import of a folder must pass before it becomes a project.
    pub fn check_import(&self, path: &str) -> Result<(), String> {
        let Ok(folder) = Path::new(path).canonicalize() else {
            return Ok(());
        };
        if crate::folder_mode::has_git_base(&folder) {
            return Ok(());
        }
        if self
            .dir
            .canonicalize()
            .is_ok_and(|state| state.starts_with(&folder))
        {
            return Err(
                "This folder holds the data of the controller. Select another folder.".into(),
            );
        }
        // A subfolder of a checkout is not a plain folder.
        if folder.ancestors().any(|dir| dir.join(".git").exists()) {
            return Ok(());
        }
        if self.is_collection_root(&folder) {
            return Err(COLLECTION_ROOT_REFUSAL.to_string());
        }
        if self
            .explorer
            .browse_path(&folder.to_string_lossy())
            .is_err()
        {
            return Err(
                "A folder without Git must be inside a project root that the folder picker offers."
                    .into(),
            );
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn locate_with_guidance(&self, _: &str, _: &str) -> Result<Project, String> {
        Err("Creating AGENTS.md during enrollment requires a Linux controller.".into())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn locate_with_guidance(&self, id: &str, path: &str) -> Result<Project, String> {
        if self.on_phone() {
            return Err(
                "Creating AGENTS.md during enrollment is unavailable on this controller.".into(),
            );
        }
        let _guard = ENROLLMENT_GATE.lock().map_err(|e| e.to_string())?;
        self.board.project(id).map_err(|e| e.to_string())?;
        let folder = self.explorer.browse_path(path).map_err(|e| e.to_string())?;
        let pinned = PinnedFolder::open(path, &folder)
            .map_err(|err| format!("{err} Enroll without creating guidance."))?;
        pinned.verify_guidance_ancestors()?;
        let (kind, is_root) = folder_kind_at(&folder, &pinned.proc_path())?;
        if !is_root && kind != FolderKind::Plain {
            return Err(
                "Select the root of a Git checkout or a plain folder to create AGENTS.md.".into(),
            );
        }
        if kind == FolderKind::Plain && crate::folder_mode::too_wide(&folder) {
            return Err(TOO_WIDE.to_string());
        }
        self.check_import(&folder.to_string_lossy())?;
        let branch = enrollment_git(&pinned.proc_path())
            .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
            .output()
            .ok()
            .filter(|out| out.status.success())
            .and_then(|out| String::from_utf8(out.stdout).ok())
            .map(|name| name.trim_end_matches('\n').to_owned())
            .filter(|name| !name.is_empty());
        self.create_enrollment_guidance(id, &pinned)?;
        pinned.verify()?;
        self.board
            .set_project_location(id, pinned.directory()?, None, branch.as_deref())
            .map_err(|err| err.to_string())
    }

    #[cfg(not(target_os = "linux"))]
    pub(crate) fn initialize_project_folder(
        &self,
        _: &str,
        _: &str,
        _: bool,
    ) -> Result<Project, String> {
        Err("Git folder initialization is only available on a Linux controller.".into())
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn initialize_project_folder(
        &self,
        id: &str,
        path: &str,
        create_agents_md: bool,
    ) -> Result<Project, String> {
        use crate::effect::effect_key;
        use rustix::fs::{mkdirat, openat, renameat_with, unlinkat, AtFlags, Mode, RenameFlags};
        use std::os::unix::fs::MetadataExt;

        if create_agents_md && self.on_phone() {
            return Err(
                "Creating AGENTS.md during enrollment is unavailable on this controller.".into(),
            );
        }
        let _guard = ENROLLMENT_GATE.lock().map_err(|e| e.to_string())?;
        self.board.project(id).map_err(|e| e.to_string())?;
        let folder = self.explorer.browse_path(path).map_err(|e| e.to_string())?;
        // A plain collection root never becomes one project's folder. The
        // canonical folder comparison covers canonical aliases of the root;
        // subfolders and Git checkouts keep their existing flows.
        if self.is_collection_root(&folder)
            && folder_kind_at(&folder, &folder)
                .map(|(kind, _)| kind == FolderKind::Plain)
                .unwrap_or(false)
        {
            return Err(COLLECTION_ROOT_REFUSAL.to_string());
        }
        let pinned = if create_agents_md {
            PinnedFolder::open(path, &folder)
                .map_err(|err| format!("{err} Enroll without creating guidance."))?
        } else {
            PinnedFolder::open_with_path(&folder, &folder)?
        };
        let directory = pinned.directory()?;
        let fd = &pinned.fd;
        let cwd = pinned.proc_path();
        let check_plain = || -> Result<(), String> {
            if create_agents_md {
                pinned.verify_guidance_ancestors()?;
            } else {
                pinned.verify()?;
            }
            if self.explorer.browse_path(path).map_err(|e| e.to_string())? != folder {
                return Err(
                    "The selected folder moved. Check its location before enrolling.".into(),
                );
            }
            if folder_kind_at(&folder, &cwd)?.0 != FolderKind::Plain {
                return Err(
                    "This folder is already a Git checkout. Enroll it without initialization."
                        .into(),
                );
            }
            Ok(())
        };
        check_plain()?;
        // Check access on the pinned directory before reserving intent. A
        // failed check cannot create a staging directory; a failed mkdirat
        // can leave one behind on some filesystems.
        pinned
            .check_write()
            .map_err(|err| format!("Could not prepare Git initialization: {err}"))?;

        let key = effect_key(&["project.initialize_git", directory]);
        let nonce = uuid::Uuid::new_v4();
        let intent = format!("{id}:{nonce}");
        if self.effects.begin(&key, &intent)?.into_record().intent_id != intent {
            return Err("An earlier Git initialization was recorded for this folder. Check its Git state before enrolling; initialization will not be retried.".into());
        }

        // Prepare Git metadata in a private folder on the same mount, then
        // install it atomically without replacing any existing .git entry.
        let stage_name = format!(".entropy-git-{nonce}");
        mkdirat(fd, stage_name.as_str(), Mode::from_raw_mode(0o700))
            .map_err(|err| format!("Could not prepare Git initialization: {err}. Check {stage_name} before enrolling; initialization will not be retried."))?;
        let preparation_error = |err: &str| {
            format!("{err} Git was not installed in the selected folder. Check {stage_name} for partial Git metadata; no files were removed.")
        };
        let stage = openat(fd, stage_name.as_str(), PIN_DIR_FLAGS, Mode::empty())
            .map_err(|err| preparation_error(&err.to_string()))?;
        let stage_path = proc_fd_path(&stage);
        let stage_meta =
            fs::metadata(&stage_path).map_err(|err| preparation_error(&err.to_string()))?;
        // A writable parent can replace the staging entry before openat.
        // Only let Git write inside a private directory owned by this user.
        if stage_meta.uid() != unsafe { libc::geteuid() } || stage_meta.mode() & 0o077 != 0 {
            return Err(preparation_error("Git staging folder is not private."));
        }
        let out = enrollment_git(&stage_path)
            .args([
                "--git-dir=.git",
                "--work-tree=.",
                "init",
                "--quiet",
                "--template=",
                "--shared=false",
            ])
            .output()
            .map_err(|err| preparation_error(&format!("Cannot start Git: {err}")))?;
        if !out.status.success() {
            return Err(preparation_error(&format!(
                "Git initialization failed ({}).",
                out.status
            )));
        }
        let head = enrollment_git(&stage_path)
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .output()
            .map_err(|err| {
                preparation_error(&format!("Cannot confirm the initial branch: {err}"))
            })?;
        let branch = std::str::from_utf8(&head.stdout)
            .ok()
            .filter(|_| head.status.success())
            .and_then(|name| name.strip_prefix("refs/heads/"))
            .and_then(|name| name.strip_suffix('\n'))
            .ok_or_else(|| preparation_error("Git did not report an initial branch."))?;
        check_plain().map_err(|err| preparation_error(&err))?;
        renameat_with(&stage, ".git", fd, ".git", RenameFlags::NOREPLACE)
            .map_err(|err| preparation_error(&format!("Cannot install .git: {err}")))?;
        // Never delete files or recurse, even if the directory was changed.
        let _ = unlinkat(fd, stage_name.as_str(), AtFlags::REMOVEDIR);

        let bind_error =
            |err| format!("Git was initialized. The project location was not confirmed: {err}");
        self.effects.complete(&key, directory).map_err(bind_error)?;
        if create_agents_md {
            self.create_enrollment_guidance(id, &pinned)
                .map_err(bind_error)?;
        }
        pinned.verify().map_err(bind_error)?;
        self.board
            .set_project_location(id, directory, None, Some(branch))
            .map_err(|err| bind_error(err.to_string()))
    }

    #[cfg(target_os = "linux")]
    fn create_enrollment_guidance(
        &self,
        id: &str,
        pinned: &PinnedFolder<'_>,
    ) -> Result<(), String> {
        use rustix::fs::{fsync, linkat, openat, AtFlags, Mode, OFlags, CWD};
        use rustix::io::Errno;
        use std::io::Write;

        pinned.verify_guidance_ancestors()?;
        if pinned.guidance_exists()? || pinned.entry_exists("CLAUDE.md")? {
            return Ok(());
        }
        pinned
            .check_write()
            .map_err(|err| format!("Cannot prepare AGENTS.md: {err}"))?;
        let key = pinned.guidance_key()?;
        // Opening an unnamed inode changes no directory entry. Try it before
        // reserving intent so unsupported filesystems do not bar a later retry.
        let tmp = openat(
            &pinned.fd,
            ".",
            OFlags::TMPFILE | OFlags::WRONLY | OFlags::CLOEXEC,
            Mode::from_raw_mode(0o644),
        )
        .map_err(|err| {
            format!("Cannot prepare AGENTS.md: {err}. Enroll without creating guidance.")
        })?;
        let intent = format!("{id}:{}", uuid::Uuid::new_v4());
        if self.effects.begin(&key, &intent)?.into_record().intent_id != intent {
            return Err("An earlier AGENTS.md creation was recorded. Check the folder and enroll without creating guidance; creation will not be retried.".into());
        }
        let write_error = |err: &dyn std::fmt::Display| {
            format!("Cannot confirm AGENTS.md creation: {err}. Check the folder and enroll without creating guidance; creation will not be retried.")
        };
        // An unnamed inode cannot be swapped by another writer in the folder.
        // Publish it only once all bytes are durable; linkat never replaces an entry.
        let mut tmp = fs::File::from(tmp);
        tmp.write_all(STARTER_GUIDANCE.as_bytes())
            .and_then(|()| tmp.sync_all())
            .map_err(|err| write_error(&err))?;
        pinned
            .verify_guidance_ancestors()
            .map_err(|err| format!("{err} Creation will not be retried."))?;
        // A CLAUDE.md may have appeared after consent. Do not publish a
        // generic starter that would hide the current root guidance.
        if pinned.entry_exists("CLAUDE.md")? {
            self.effects
                .reconcile(&key, "CLAUDE.md")
                .map_err(|err| write_error(&err))?;
            return Ok(());
        }
        let reference = pinned.folder.join(AGENTS_MD);
        let reference = reference
            .to_str()
            .ok_or("The guidance path is not valid UTF-8.")?;
        match linkat(
            CWD,
            proc_fd_path(&tmp),
            &pinned.fd,
            AGENTS_MD,
            AtFlags::SYMLINK_FOLLOW, // Follow only the trusted proc FD of our unnamed inode.
        ) {
            Ok(()) => {
                fsync(&pinned.fd).map_err(|err| write_error(&err))?;
                self.effects
                    .complete(&key, reference)
                    .map_err(|err| write_error(&err))?;
            }
            Err(Errno::EXIST) => {
                // A concurrent writer won; leave its entry alone.
                self.effects
                    .reconcile(&key, reference)
                    .map_err(|err| write_error(&err))?;
            }
            Err(err) => return Err(write_error(&err)),
        }
        Ok(())
    }

    pub(crate) fn phone_branch_status(
        &self,
        id: &str,
        review: &serde_json::Value,
    ) -> Option<serde_json::Value> {
        let card = self.board.card(id).ok()?;
        let repo = self.board.project(&card.project_id).ok()?;
        let url = phone_endpoint(repo.git_url.as_deref()?).ok()?;
        let attempt = review["attempt_id"].as_str()?;
        let sha = review["checks"]["candidate_revision"].as_str()?;
        let record = self
            .effects
            .get(&crate::effect::effect_key(&[
                "publish.phone_branch",
                id,
                attempt,
                sha,
                url.as_str(),
            ]))
            .ok()??;
        let branch = record.result_ref.as_deref()?.strip_prefix("refs/heads/")?;
        Some(phone_branch_result(branch, sha))
    }

    pub(crate) fn phone_candidate_patch(&self, card_id: &str) -> Result<Vec<u8>, String> {
        use std::io::Read;
        use std::process::Stdio;
        let card = self.board.card(card_id).map_err(|err| err.to_string())?;
        let review = self
            .board
            .review_state(card_id)
            .map_err(|err| err.to_string())?;
        let revision = |field: &str| {
            review["checks"][field]
                .as_str()
                .filter(|value| {
                    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
                })
                .ok_or("There is no Git candidate to export.")
        };
        let root = self.phone_workspace(&card.project_id, false)?;
        let candidate = revision("candidate_revision")?;
        if crate::verifier::git(
            &root,
            &[
                "rev-parse",
                "--verify",
                &format!("refs/entropy/verified/{candidate}"),
            ],
        )? != candidate
        {
            return Err("The candidate Git commit is no longer available.".into());
        }
        let mut git = crate::execution::controller_git()
            .current_dir(root)
            .args([
                "diff",
                "--binary",
                "--full-index",
                "--no-ext-diff",
                "--no-textconv",
                revision("base_revision")?,
                candidate,
                "--",
            ])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| err.to_string())?;
        const MAX: usize = 16 * 1024 * 1024;
        let mut bytes = Vec::new();
        let read = git
            .stdout
            .take()
            .expect("piped Git diff")
            .take(MAX as u64 + 1)
            .read_to_end(&mut bytes);
        if read.is_err() || bytes.len() > MAX {
            let _ = git.kill();
            let _ = git.wait();
            return Err("Could not read the patch or it exceeds 16 MiB.".into());
        }
        if !git.wait().map_err(|err| err.to_string())?.success() {
            return Err("Git could not export the candidate patch.".into());
        }
        Ok(bytes)
    }

    pub(crate) fn create_phone_project(
        &self,
        name: &str,
        git_url: Option<&str>,
    ) -> Result<Project, String> {
        let source = git_url.map(phone_endpoint).transpose()?;
        let project = self
            .board
            .create_project(name)
            .map_err(|err| err.to_string())?;
        let root = match self.phone_workspace(&project.id, true) {
            Ok(root) => root,
            Err(error) => {
                let _ = self.board.delete_project(&project.id);
                return Err(error);
            }
        };
        let result = (|| {
            let path = root.to_str().ok_or("Invalid phone workspace path.")?;
            if let Some(url) = &source {
                let mut cmd = crate::execution::controller_git();
                self.phone_git_credentials(&mut cmd, url)?;
                let out = cmd
                    .args([
                        "clone",
                        "--depth",
                        "1",
                        "--no-local",
                        "--",
                        url.as_str(),
                        path,
                    ])
                    .output()
                    .map_err(|err| err.to_string())?;
                if !out.status.success() {
                    return Err("Git clone failed. Check the HTTPS URL and Git credentials.".into());
                }
            } else {
                crate::verifier::git(&root, &["init", "-q", "-b", "main"])?;
                crate::verifier::git(
                    &root,
                    &[
                        "-c",
                        "user.name=Entropy",
                        "-c",
                        "user.email=entropy@localhost",
                        "commit",
                        "-q",
                        "--allow-empty",
                        "-m",
                        "Initialize workspace",
                    ],
                )?;
            }
            let branch =
                crate::verifier::git(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok();
            self.board
                .set_project_location(
                    &project.id,
                    path,
                    source.as_ref().map(url::Url::as_str),
                    branch.as_deref(),
                )
                .map_err(|err| err.to_string())
        })();
        if result.is_err() {
            let _ = std::fs::remove_dir_all(&root);
            let _ = self.board.delete_project(&project.id);
        }
        result
    }

    pub(crate) fn phone_git_credentials(
        &self,
        cmd: &mut std::process::Command,
        url: &url::Url,
    ) -> Result<(), String> {
        // Named credentials are set by the operator in the secret store,
        // never copied into project configuration or command arguments.
        let project = format!("git:{url}");
        if let Ok(token) = self.secrets.resolve_named(&project, "token") {
            cmd.env("ENTROPY_GIT_TOKEN", token).env(
                "ENTROPY_GIT_USER",
                self.secrets
                    .resolve_named(&project, "username")
                    .unwrap_or_else(|_| "x-access-token".into()),
            );
        }
        Ok(())
    }

    pub(crate) fn save_phone_git_credential(
        &self,
        value: &serde_json::Value,
    ) -> Result<(), String> {
        let url = phone_endpoint(value["url"].as_str().unwrap_or(""))?;
        let key = format!("git:{url}");
        let token = value["token"]
            .as_str()
            .ok_or("Enter the Git access token.")?;
        let username = value["username"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("x-access-token");
        if [token, username].iter().any(|s| s.contains(['\r', '\n'])) {
            return Err("Git credentials cannot contain line breaks.".into());
        }
        self.secrets.save_named(&key, "token", token)?;
        self.secrets.save_named(&key, "username", username)
    }

    pub(crate) fn publish_phone_branch(
        &self,
        id: &str,
        value: &serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        use crate::{board::CardStatus, effect::effect_key, verifier};

        let _activity = self.phone_runs.start()?;
        let _lock = self.publish_gate.lock().map_err(|err| err.to_string())?;
        let card = self.board.card(id).map_err(|err| err.to_string())?;
        let project = self
            .board
            .project(&card.project_id)
            .map_err(|err| err.to_string())?;
        if self
            .board
            .project_settings(&project.id)
            .map_err(|err| err.to_string())?
            .network_forbidden()
        {
            return Err("Project policy does not allow Git publication on the network.".into());
        }
        let review = self.board.review_state(id).map_err(|err| err.to_string())?;
        let attempt = review["attempt_id"]
            .as_str()
            .ok_or("There is no candidate to publish.")?;
        let sha = review["checks"]["candidate_revision"]
            .as_str()
            .filter(|value| {
                matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
            })
            .ok_or("The candidate has no Git commit.")?;
        if card.status != CardStatus::Done
            || value["attempt_id"].as_str() != Some(attempt)
            || !review["history"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|event| event["kind"] == "review.approved" && event["attempt_id"] == attempt)
        {
            return Err("Approve this exact candidate before publishing a branch.".into());
        }
        let url = phone_endpoint(
            project
                .git_url
                .as_deref()
                .ok_or("This project has no HTTPS Git remote.")?,
        )?;
        let root = self.phone_workspace(&project.id, false)?;
        let sealed = format!("refs/entropy/verified/{sha}");
        if verifier::git(&root, &["rev-parse", "--verify", &sealed])? != sha {
            return Err("The approved Git commit is no longer available.".into());
        }
        let branch = format!("entropy/{id}-{}", &sha[..12]);
        let reference = format!("refs/heads/{branch}");
        if card.project_id != project.id
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("The card cannot be mapped to a Git branch.".into());
        }
        let git = || {
            let mut cmd = crate::execution::controller_git();
            self.phone_git_credentials(&mut cmd, &url)?;
            cmd.current_dir(&root);
            Ok::<_, String>(cmd)
        };
        let key = effect_key(&["publish.phone_branch", id, attempt, sha, url.as_str()]);
        let observed = git()?
            .args(["ls-remote", "--refs", "--", url.as_str(), &reference])
            .output()
            .map_err(|err| err.to_string())?;
        if !observed.status.success() {
            return Err(
                "Cannot read the remote branch. Check the network and Git credentials.".into(),
            );
        }
        let observed = String::from_utf8_lossy(&observed.stdout);
        if let Some((head, _)) = observed.trim().split_once('\t') {
            if head != sha {
                return Err("The remote branch has a different commit. Nothing was pushed.".into());
            }
            self.effects.begin(&key, attempt)?;
            self.effects.reconcile(&key, &reference)?;
        } else {
            if self.effects.get(&key)?.is_some() {
                return Err("The result of an earlier push is unknown. Check the remote; the phone will not replay it.".into());
            }
            // A new reservation is durable before the Git process starts.
            // The publication lock makes the read/reserve sequence exclusive.
            self.effects.begin(&key, attempt)?;
            let push = git()?
                .args([
                    "push",
                    "--no-verify",
                    &format!("--force-with-lease={reference}:"),
                    "--",
                    url.as_str(),
                    &format!("{sealed}:{reference}"),
                ])
                .output()
                .map_err(|err| err.to_string())?;
            if !push.status.success() {
                return Err(
                    "Git did not confirm the push. Check the remote branch and credential.".into(),
                );
            }
            self.effects.complete(&key, &reference)?;
        }
        Ok(phone_branch_result(&branch, sha))
    }
}

fn phone_branch_result(branch: &str, sha: &str) -> serde_json::Value {
    serde_json::json!({"status":"branch_pushed","message":"Branch pushed (no PR on this phone)","branch":branch,"revision":sha})
}

/// Dedicated project folders under the allowed picker roots.
///
/// A creation makes one exclusive, dedicated Git checkout named by the
/// trimmed project name, directly inside one exact allowed root. A plain
/// collection root is protected: it stays a root for browsing and new
/// projects, and the controller never initializes it as a single project.
/// The access preflight is read-only; it never writes a probe file and
/// never changes permissions.
impl crate::controller::Controller {
    /// True when the canonical `folder` is one of the allowed picker roots.
    /// Callers pass the canonical path from `browse_path`, so canonical
    /// aliases of a root are caught as well.
    fn is_collection_root(&self, folder: &Path) -> bool {
        self.explorer
            .roots()
            .iter()
            .any(|root| Path::new(root) == folder)
    }

    /// The picker roots for project creation and import, each with what the
    /// controller can do there. Read-only: the preflight never writes.
    pub(crate) fn project_root_statuses(&self) -> Vec<ProjectRootStatus> {
        self.explorer
            .roots()
            .into_iter()
            .map(|path| {
                let (can_create, can_import, problem) = self.project_root_verdict(Path::new(&path));
                ProjectRootStatus {
                    path,
                    can_create,
                    can_import,
                    problem,
                }
            })
            .collect()
    }

    /// What the controller can do with one root. Creation requires a plain,
    /// writable root; import requires the root itself to be a Git checkout.
    /// Anything else (missing, a symlink, a broken Git state, a folder
    /// inside a checkout) refuses creation with a concrete problem.
    fn project_root_verdict(&self, root: &Path) -> (bool, bool, String) {
        match fs::symlink_metadata(root) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return (
                    false,
                    false,
                    "The root folder is missing on the controller host. Recreate it or set ENTROPY_FS_ROOTS to a folder that exists.".into(),
                );
            }
            // Path resolution failed: an ancestor folder cannot be entered.
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                return (false, false, root_access_guidance(root, "enter"));
            }
            Err(err) => {
                return (
                    false,
                    false,
                    format!("Cannot inspect the root folder: {err}"),
                );
            }
            Ok(meta) if meta.file_type().is_symlink() => {
                return (
                    false,
                    false,
                    "The root folder is a symlink. Choose a real directory.".into(),
                );
            }
            Ok(meta) if !meta.is_dir() => {
                return (false, false, "The root is not a directory.".into());
            }
            Ok(_) => {}
        }
        match folder_kind_at(root, root) {
            Ok((FolderKind::Checkout, true)) => (
                false,
                true,
                "This root is itself a Git checkout. Import it instead of creating a project inside it.".into(),
            ),
            Ok((FolderKind::Checkout, false)) => (
                false,
                false,
                "This root is inside a Git checkout. Choose the checkout root itself or a plain collection root.".into(),
            ),
            Ok((FolderKind::Plain, _)) => match root_access_problem(root) {
                None => (true, false, String::new()),
                Some(problem) => (false, false, problem),
            },
            // Broken or unknown Git metadata is a hidden state: refuse it.
            Err(problem) => (false, false, problem),
        }
    }

    /// Create one dedicated project folder: a new exclusive Git checkout
    /// named by the trimmed project name, directly inside one exact allowed
    /// root. Any failure after the folder exists removes it and the project
    /// row, so a failed creation never leaves an orphan behind.
    pub(crate) fn create_project_folder(
        &self,
        name: &str,
        root: &str,
    ) -> Result<Project, CreateProjectFolderError> {
        let name = safe_project_folder_name(name).map_err(CreateProjectFolderError::Refused)?;
        // The root must be one exact allowed root: no traversal, no nested
        // creation, no path the controller has not vouched for.
        if !self
            .explorer
            .roots()
            .iter()
            .any(|allowed| allowed.as_str() == root)
        {
            return Err(CreateProjectFolderError::Refused(format!(
                "{root} is not an allowed project root. Choose one of the listed roots; the controller creates the project folder directly inside it."
            )));
        }
        let root = Path::new(root);
        let (can_create, _, problem) = self.project_root_verdict(root);
        if !can_create {
            return Err(CreateProjectFolderError::Refused(problem));
        }
        let child = root.join(name);
        // Persist the intent before any effect, then clean up both sides on
        // every failure path.
        let project = self
            .board
            .create_project(name)
            .map_err(|err| CreateProjectFolderError::Refused(err.to_string()))?;
        // Only the request that won the exclusive mkdir owns this directory.
        let result = match fs::create_dir(&child) {
            Ok(()) => {
                let result = self.initialize_created_project_folder(&project.id, &child);
                if result.is_err() {
                    // Never recursively delete unrelated files added during setup.
                    let _ = fs::remove_dir_all(child.join(".git"));
                    let _ = fs::remove_dir(&child);
                }
                result
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                Err(CreateProjectFolderError::Conflict(format!(
                    "A project folder already exists at {}. Choose another name.",
                    child.display()
                )))
            }
            Err(err) => Err(CreateProjectFolderError::Refused(format!(
                "Cannot create the project folder: {err}"
            ))),
        };
        if result.is_err() {
            let _ = self.board.delete_project(&project.id);
        }
        result
    }

    fn initialize_created_project_folder(
        &self,
        id: &str,
        child: &Path,
    ) -> Result<Project, CreateProjectFolderError> {
        let refused = CreateProjectFolderError::Refused;
        let out = enrollment_git(child)
            .args(["init", "--quiet", "--template=", "--shared=false"])
            .output()
            .map_err(|err| refused(format!("Cannot start Git: {err}")))?;
        if !out.status.success() {
            return Err(refused(format!(
                "Git initialization failed ({}).",
                out.status
            )));
        }
        let head = enrollment_git(child)
            .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
            .output()
            .map_err(|err| refused(format!("Cannot confirm the initial branch: {err}")))?;
        let branch = std::str::from_utf8(&head.stdout)
            .ok()
            .filter(|_| head.status.success())
            .map(str::trim)
            .filter(|branch| !branch.is_empty())
            .ok_or_else(|| refused("Git did not report an initial branch.".to_string()))?;
        let directory = child
            .to_str()
            .ok_or_else(|| refused("The project folder path is not valid UTF-8.".to_string()))?;
        self.board
            .set_project_location(id, directory, None, Some(branch))
            .map_err(|err| refused(err.to_string()))
    }
}

/// The trimmed project name as one safe folder component. Mirrors the client
/// checks in the web form; the controller validates again.
fn safe_project_folder_name(raw: &str) -> Result<&str, String> {
    const SHAPE: &str = "Use one folder name without slashes or control characters. Do not use \".\", \"..\" or \".git\".";
    let name = raw.trim();
    if name.is_empty() {
        return Err("Enter the project name.".into());
    }
    if matches!(name, "." | "..") || name.eq_ignore_ascii_case(".git") {
        return Err(SHAPE.into());
    }
    if name.contains(['/', '\\']) || name.chars().any(char::is_control) {
        return Err(SHAPE.into());
    }
    if name.len() > 255 {
        return Err("Shorten the folder name to 255 bytes or less.".into());
    }
    Ok(name)
}

/// Read-only access preflight for one picker root: open it without following
/// links and check write and traverse access for the controller account.
/// It never writes a probe file and never changes permissions. `None` means
/// the controller can create a child folder there.
#[cfg(target_os = "linux")]
fn root_access_problem(root: &Path) -> Option<String> {
    use rustix::fs::{accessat, openat2, Access, AtFlags, Mode, ResolveFlags, CWD};
    use rustix::io::Errno;
    let fd = match openat2(
        CWD,
        root,
        rustix::fs::OFlags::RDONLY
            .union(rustix::fs::OFlags::DIRECTORY)
            .union(rustix::fs::OFlags::NOFOLLOW)
            .union(rustix::fs::OFlags::CLOEXEC),
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => {
            return Some("The root folder is missing on the controller host. Recreate it or set ENTROPY_FS_ROOTS to a folder that exists.".into());
        }
        Err(Errno::NOTDIR) => return Some("The root is not a directory.".into()),
        Err(Errno::LOOP) => {
            return Some("The root folder is a symlink. Choose a real directory.".into());
        }
        Err(Errno::ACCESS) => return Some(root_access_guidance(root, "enter")),
        Err(err) => return Some(format!("Cannot inspect the root folder: {err}")),
    };
    match accessat(
        &fd,
        ".",
        Access::WRITE_OK | Access::EXEC_OK,
        AtFlags::EACCESS,
    ) {
        Ok(()) => None,
        Err(_) => Some(root_access_guidance(root, "write")),
    }
}

/// Other controllers have no portable read-only access check; the exclusive
/// create itself remains the enforcement point there.
#[cfg(not(target_os = "linux"))]
fn root_access_problem(_root: &Path) -> Option<String> {
    None
}

/// Concrete, actionable guidance for a refused root: name the controller
/// account. Container IDs can differ from the host IDs.
#[cfg(target_os = "linux")]
fn root_access_guidance(root: &Path, access: &str) -> String {
    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    format!(
        "Permission denied: the controller account (uid {uid}, gid {gid}) cannot {access} {}. Check that the bind-mount is read-write and that the mapped host account can write to and enter the folder. Container IDs can differ from host IDs. Entropy never changes folder permissions.",
        root.display()
    )
}

#[cfg(not(target_os = "linux"))]
fn root_access_guidance(root: &Path, access: &str) -> String {
    format!(
        "Permission denied: the controller cannot {access} {}. Give the controller account the mount on the host. Entropy never changes folder permissions.",
        root.display()
    )
}

#[cfg(target_os = "linux")]
const PIN_DIR_FLAGS: rustix::fs::OFlags = rustix::fs::OFlags::RDONLY
    .union(rustix::fs::OFlags::DIRECTORY)
    .union(rustix::fs::OFlags::NOFOLLOW)
    .union(rustix::fs::OFlags::CLOEXEC);

#[cfg(target_os = "linux")]
fn proc_fd_path(fd: &impl std::os::fd::AsRawFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

/// Keep the directory selected under a browse root pinned for all writes.
/// Recheck its path before publishing and before binding it to the project.
#[cfg(target_os = "linux")]
struct PinnedFolder<'a> {
    fd: std::os::fd::OwnedFd,
    folder: &'a Path,
}

#[cfg(target_os = "linux")]
impl<'a> PinnedFolder<'a> {
    fn open(path: &str, folder: &'a Path) -> Result<Self, String> {
        Self::open_with_path(Path::new(path), folder)
    }

    fn open_with_path(path: &Path, folder: &'a Path) -> Result<Self, String> {
        use rustix::fs::{openat2, Mode, ResolveFlags, CWD};
        if !path.is_absolute()
            || path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            return Err("Select an absolute folder path without parent traversal.".into());
        }
        let fd = openat2(
            CWD,
            path,
            PIN_DIR_FLAGS,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
        .map_err(|e| format!("Cannot open the folder without following links: {e}"))?;
        let pinned = Self { fd, folder };
        pinned.verify()?;
        Ok(pinned)
    }

    fn directory(&self) -> Result<&str, String> {
        self.folder
            .to_str()
            .ok_or_else(|| "The folder path is not valid UTF-8.".into())
    }

    fn proc_path(&self) -> PathBuf {
        proc_fd_path(&self.fd)
    }

    fn verify(&self) -> Result<(), String> {
        if fs::read_link(self.proc_path()).ok().as_deref() != Some(self.folder) {
            return Err("The selected folder moved. Check its location before enrolling.".into());
        }
        Ok(())
    }

    fn verify_guidance_ancestors(&self) -> Result<(), String> {
        use rustix::fs::{fstat, open, openat, Mode, OFlags};

        let refusal = "Cannot create AGENTS.md unless every parent folder is owned by the controller user or root and is not group- or world-writable. Enroll without creating guidance.";
        // A writer in any parent can move a descendant out of the browse root.
        // Walk down from / with pinned parents and compare the final inode to
        // the selected directory. Repeat before publication to detect changes
        // since preview/preparation. This does not lock out the host owner;
        // publication authorizes the pinned directory, never a replacement path.
        let euid = unsafe { libc::geteuid() };
        let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let mut dir = open("/", flags, Mode::empty()).map_err(|_| refusal)?;
        for part in self.folder.components().skip(1) {
            let meta = fstat(&dir).map_err(|_| refusal)?;
            if (meta.st_uid != euid && meta.st_uid != 0) || meta.st_mode & 0o022 != 0 {
                return Err(refusal.into());
            }
            dir = openat(&dir, part.as_os_str(), flags, Mode::empty()).map_err(|_| refusal)?;
        }
        let current = fstat(&dir).map_err(|_| refusal)?;
        let selected = fstat(&self.fd).map_err(|_| refusal)?;
        if (current.st_dev, current.st_ino) != (selected.st_dev, selected.st_ino) {
            return Err(refusal.into());
        }
        self.verify()
            .map_err(|err| format!("{err} Enroll without creating guidance."))
    }

    fn check_write(&self) -> rustix::io::Result<()> {
        use rustix::fs::{accessat, Access, AtFlags};
        accessat(
            &self.fd,
            ".",
            Access::WRITE_OK | Access::EXEC_OK,
            AtFlags::EACCESS,
        )
    }

    fn guidance_exists(&self) -> Result<bool, String> {
        self.entry_exists(AGENTS_MD)
    }

    fn entry_exists(&self, name: &str) -> Result<bool, String> {
        use rustix::fs::{statat, AtFlags};
        use rustix::io::Errno;
        match statat(&self.fd, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(_) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(e) => Err(format!("Cannot inspect {name}: {e}")),
        }
    }

    fn guidance_key(&self) -> Result<String, String> {
        Ok(crate::effect::effect_key(&[
            "project.create_agents_md",
            self.directory()?,
        ]))
    }
}

fn enrollment_git(folder: &Path) -> std::process::Command {
    let mut git = crate::execution::controller_git();
    // Keep the user's Git config (including init.defaultBranch), but never
    // inherit an alternate Git directory, work tree, template, or config.
    for (name, _) in std::env::vars_os() {
        if name.as_encoded_bytes().starts_with(b"GIT_") {
            git.env_remove(name);
        }
    }
    git.env("LC_ALL", "C")
        .env("GIT_DISCOVERY_ACROSS_FILESYSTEM", "1")
        .current_dir(folder);
    git
}

const MAX_REMOTE_CONFIG_BYTES: usize = 256 * 1024;
const HIDDEN_REMOTE_URL: &str = "[hidden]";

#[derive(serde::Serialize)]
pub(crate) struct ProjectGitRemotes {
    remotes: Vec<ProjectGitRemote>,
}

#[derive(Default, serde::Serialize)]
struct ProjectGitRemote {
    name: String,
    fetch: Vec<String>,
    push: Vec<String>,
}

/// Read one checkout's local config without using remote resolution or any
/// forge settings. Only display strings cross the HTTP boundary.
pub(crate) fn enrolled_remotes(project: &Project) -> Option<ProjectGitRemotes> {
    let directory = Path::new(project.directory.as_deref()?);
    if directory.canonicalize().ok()?.as_os_str() != directory.as_os_str() {
        return None;
    }
    let (git_dir, common_dir) = remote_config_dirs(directory)?;
    let config = open_git_metadata(&common_dir.join("config"), MAX_REMOTE_CONFIG_BYTES)?;
    // These commands deliberately run outside the checkout. Git's normal
    // checkout discovery (including rev-parse --show-toplevel) loads config
    // includes before the config builtin can apply --no-includes.
    let git = || {
        let mut command = enrollment_git(directory.ancestors().last().unwrap_or(directory));
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .stdin(Stdio::null());
        command
    };
    let (success, resolved) =
        read_git_output(git().args(["rev-parse", "--resolve-git-dir"]).arg(&git_dir))?;
    if !success || resolved.strip_suffix(b"\n")? != git_dir.as_os_str().as_encoded_bytes() {
        return None;
    }
    let (success, output) = read_git_output(
        git()
            .args([
                "config",
                "--file",
                "-",
                "--no-includes",
                "--null",
                "--get-regexp",
                r"^(remote\..+\.[^.]+|core\.(bare|worktree)|extensions\.worktreeconfig)$",
            ])
            .stdin(Stdio::from(config)),
    )?;
    if !success && !output.is_empty() {
        return None;
    }
    let mut remotes = BTreeMap::<&str, ProjectGitRemote>::new();
    let mut separate_worktree_config = false;
    for record in git_config_records(&output) {
        let (key, value) = record?;
        match key {
            "extensions.worktreeconfig" => separate_worktree_config = git_config_is_true(value),
            "core.bare" | "core.worktree" => continue,
            _ => {
                let (name, field) = key.strip_prefix("remote.")?.rsplit_once('.')?;
                let row = remotes.entry(name).or_insert_with(|| ProjectGitRemote {
                    name: if unsafe_display_text(name) {
                        "[hidden]".into()
                    } else {
                        name.into()
                    },
                    ..Default::default()
                });
                let urls = match field {
                    "url" => &mut row.fetch,
                    "pushurl" => &mut row.push,
                    _ => continue,
                };
                // Git treats an explicit empty entry as a reset, not a URL.
                if value == Some(b"") {
                    urls.clear();
                } else {
                    urls.push(
                        value
                            .and_then(|url| std::str::from_utf8(url).ok())
                            .and_then(remote_display_url)
                            .unwrap_or_else(|| HIDDEN_REMOTE_URL.into()),
                    );
                }
            }
        }
    }
    validate_checkout_config(&output, &git_dir, directory)?;
    if separate_worktree_config {
        let per_worktree = git_dir.join("config.worktree");
        if !fs::symlink_metadata(&per_worktree)
            .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
        {
            let file = open_git_metadata(&per_worktree, MAX_REMOTE_CONFIG_BYTES)?;
            let (_, overrides) = read_git_output(
                git()
                    .args([
                        "config",
                        "--file",
                        "-",
                        "--no-includes",
                        "--null",
                        "--get-regexp",
                        r"^core\.(bare|worktree)$",
                    ])
                    .stdin(Stdio::from(file)),
            )?;
            validate_checkout_config(&overrides, &git_dir, directory)?;
        }
    }
    let remotes = remotes
        .into_values()
        .map(|mut row| {
            if row.push.is_empty() {
                row.push.clone_from(&row.fetch);
            }
            row
        })
        .collect();
    Some(ProjectGitRemotes { remotes })
}

fn git_config_records(output: &[u8]) -> impl Iterator<Item = Option<(&str, Option<&[u8]>)>> {
    output.split_inclusive(|byte| *byte == 0).map(|record| {
        let entry = record.strip_suffix(b"\0")?;
        let (key, value) = match entry.iter().position(|&byte| byte == b'\n') {
            Some(sep) => (&entry[..sep], Some(&entry[sep + 1..])),
            None => (entry, None),
        };
        Some((std::str::from_utf8(key).ok()?, value))
    })
}

fn validate_checkout_config(output: &[u8], git_dir: &Path, checkout: &Path) -> Option<()> {
    let mut bare = false;
    let mut worktree = None;
    for record in git_config_records(output) {
        match record? {
            ("core.bare", value) => bare = git_config_is_true(value),
            ("core.worktree", value) => worktree = Some(std::str::from_utf8(value?).ok()?),
            _ => {}
        }
    }
    (!bare
        && worktree
            .is_none_or(|path| git_dir.join(path).canonicalize().ok().as_deref() == Some(checkout)))
    .then_some(())
}

fn git_config_is_true(value: Option<&[u8]>) -> bool {
    !value.is_some_and(|v| {
        v.is_empty()
            || [b"false".as_slice(), b"no", b"off", b"0"]
                .iter()
                .any(|off| v.eq_ignore_ascii_case(off))
    })
}

fn read_git_output(command: &mut Command) -> Option<(bool, Vec<u8>)> {
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut bytes = Vec::new();
    let read = child
        .stdout
        .take()?
        .take(MAX_REMOTE_CONFIG_BYTES as u64 + 1)
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() > MAX_REMOTE_CONFIG_BYTES {
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    let status = child.wait().ok()?;
    if !status.success() && status.code() != Some(1) {
        return None;
    }
    Some((status.success(), bytes))
}

/// Require a .git marker at the enrolled root. A linked worktree is allowed
/// only if its metadata lives under the common repo's worktrees directory
/// and points back to the same checkout; arbitrary gitdir redirects are not.
fn remote_config_dirs(directory: &Path) -> Option<(PathBuf, PathBuf)> {
    let marker = directory.join(".git");
    if fs::symlink_metadata(&marker).ok()?.is_dir() {
        if fs::symlink_metadata(marker.join("commondir"))
            .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
        {
            return Some((marker.clone(), marker));
        }
        return None;
    }
    let file = read_git_metadata(&marker)?;
    let git_dir = directory
        .join(file.strip_prefix("gitdir: ")?)
        .canonicalize()
        .ok()?;
    let worktrees = git_dir.parent()?;
    if worktrees.file_name()? != "worktrees"
        || read_git_metadata(&git_dir.join("commondir"))? != "../.."
        || git_dir
            .join(read_git_metadata(&git_dir.join("gitdir"))?)
            .canonicalize()
            .ok()?
            != marker
    {
        return None;
    }
    let common_dir = worktrees.parent()?.to_path_buf();
    Some((git_dir, common_dir))
}

fn read_git_metadata(path: &Path) -> Option<String> {
    const MAX_PATH_BYTES: usize = 4096;
    let mut value = String::new();
    open_git_metadata(path, MAX_PATH_BYTES)?
        .take(MAX_PATH_BYTES as u64 + 1)
        .read_to_string(&mut value)
        .ok()?;
    (value.len() <= MAX_PATH_BYTES).then(|| value.trim_end_matches(['\r', '\n']).to_owned())
}

fn open_git_metadata(path: &Path, max: usize) -> Option<fs::File> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let file: fs::File = {
        use rustix::fs::{openat2, Mode, OFlags, ResolveFlags, CWD};
        openat2(
            CWD,
            path,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS,
        )
        .ok()?
        .into()
    };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let file = {
        if path.canonicalize().ok()?.as_os_str() != path.as_os_str()
            || !fs::symlink_metadata(path).ok()?.is_file()
        {
            return None;
        }
        fs::File::open(path).ok()?
    };
    let meta = file.metadata().ok()?;
    (meta.is_file() && meta.len() <= max as u64).then_some(file)
}

fn unsafe_display_text(text: &str) -> bool {
    text.chars().any(|c| c.is_control() || matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

fn remote_display_url(raw: &str) -> Option<String> {
    if raw.len() > 4096
        || unsafe_display_text(raw)
        || raw.chars().any(char::is_whitespace)
        || raw.contains('\\')
    {
        return None;
    }
    let raw = raw.split(['?', '#']).next()?;
    if unsafe_display_text(
        &percent_encoding::percent_decode_str(raw)
            .decode_utf8()
            .ok()?,
    ) {
        return None;
    }
    if let Some((scheme, tail)) = raw.split_once("://") {
        if !["http", "https", "ssh", "git"]
            .iter()
            .any(|s| scheme.eq_ignore_ascii_case(s))
        {
            return None;
        }
        let authority = tail.split('/').next()?;
        let host = authority.rsplit('@').next()?;
        if host.is_empty() || host.contains('%') || authority.matches('@').count() > 1 {
            return None;
        }
        let mut url = url::Url::parse(raw).ok()?;
        url::Host::parse(url.host_str()?).ok()?;
        url.set_password(None).ok()?;
        url.set_username("").ok()?;
        return Some(url.into());
    }

    // Git's SCP form has no URI scheme. Accept a network host and a path,
    // not an ext:: helper command, drive path, or alternate scheme.
    let (user, target) = raw
        .split_once('@')
        .map_or((None, raw), |(u, t)| (Some(u), t));
    if user.is_some_and(|u| u.is_empty() || u.contains([':', '/', '%'])) {
        return None;
    }
    let (host, path) = if target.starts_with('[') {
        let (host, path) = target.split_once("]:")?;
        (&target[..host.len() + 1], path)
    } else {
        target.split_once(':')?
    };
    if host.is_empty()
        || host.contains(['/', '%', '@'])
        || path.is_empty()
        || path.contains([':', '@'])
        || (user.is_none() && !host.contains(['.', ':']) && host != "localhost")
    {
        return None;
    }
    let host = url::Host::parse(host).ok()?;
    Some(format!("{host}:{path}"))
}

#[derive(Clone, Copy)]
pub(crate) enum EnrolledOriginError {
    Unavailable,
    Ambiguous,
}

impl std::fmt::Display for EnrolledOriginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cannot identify one exact origin for the enrolled Git checkout.")
    }
}

/// The stored clone URL is authoritative. For an enrolled local checkout,
/// read one local origin without includes, config inheritance or URL rewrites.
pub(crate) fn enrolled_origin(
    project: &Project,
) -> Result<Option<Cow<'_, str>>, EnrolledOriginError> {
    if let Some(url) = &project.git_url {
        return Ok(Some(Cow::Borrowed(url)));
    }
    let Some(directory) = project.directory.as_deref().map(Path::new) else {
        return Ok(None);
    };
    let invalid = EnrolledOriginError::Unavailable;
    let canonical = directory.canonicalize().map_err(|_| invalid)?;
    if canonical.as_os_str() != directory.as_os_str() {
        return Err(invalid);
    }
    let top = enrollment_git(&canonical)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|_| invalid)?;
    if !top.status.success() {
        return Ok(None);
    }
    let path = std::str::from_utf8(&top.stdout)
        .ok()
        .and_then(|s| s.strip_suffix('\n'))
        .ok_or(invalid)?;
    if Some(path) != canonical.to_str() {
        return Err(invalid);
    }
    let output = enrollment_git(&canonical)
        .args([
            "config",
            "--local",
            "--no-includes",
            "--null",
            "--get-all",
            "remote.origin.url",
        ])
        .output()
        .map_err(|_| invalid)?;
    if output.status.code() == Some(1) && output.stdout.is_empty() {
        return Ok(None);
    }
    let origin = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|s| s.strip_suffix('\0'))
        .filter(|s| !s.is_empty())
        .ok_or(invalid)?;
    if !output.status.success() {
        return Err(invalid);
    }
    if origin.contains('\0') {
        return Err(EnrolledOriginError::Ambiguous);
    }
    Ok(Some(Cow::Owned(origin.to_owned())))
}

/// Read origins for legacy classification only. Git can discover a parent
/// checkout and use controller-supplied `insteadOf` configuration. Check both
/// the clean and inherited Git configurations before choosing an adapter.
pub(crate) fn legacy_checkout_origins(
    project: &Project,
) -> Result<(Vec<String>, String), &'static str> {
    let invalid = "Cannot identify one exact origin for the enrolled Git checkout.";
    let directory = project.directory.as_deref().map(Path::new).ok_or(invalid)?;
    let canonical = directory.canonicalize().map_err(|_| invalid)?;
    if canonical.as_os_str() != directory.as_os_str() {
        return Err(invalid);
    }
    let get = |mut command: std::process::Command, args: &[&str], ending: char| {
        let output = command.args(args).output().map_err(|_| invalid)?;
        if !output.status.success() {
            return Err(invalid);
        }
        std::str::from_utf8(&output.stdout)
            .ok()
            .and_then(|value| value.strip_suffix(ending))
            .filter(|value| !value.is_empty() && !value.contains(['\0', '\n', '\r']))
            .map(str::to_owned)
            .ok_or(invalid)
    };
    let clean = || enrollment_git(&canonical);
    let inherited = || {
        let mut git = crate::execution::controller_git();
        git.current_dir(&canonical);
        git
    };
    let root = ["rev-parse", "--show-toplevel"];
    if get(clean(), &root, '\n')? != get(inherited(), &root, '\n')? {
        return Err(invalid);
    }
    let raw = [
        "config",
        "--includes",
        "--null",
        "--get-all",
        "remote.origin.url",
    ];
    let rewritten = ["remote", "get-url", "--all", "origin"];
    let origins = vec![
        get(clean(), &raw, '\0')?,
        get(inherited(), &raw, '\0')?,
        get(clean(), &rewritten, '\n')?,
    ];
    Ok((origins, get(inherited(), &rewritten, '\n')?))
}

fn marker(path: &Path) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(format!("Cannot inspect the folder's Git state: {err}")),
    }
}

/// Returns the kind and whether the selected folder is the exact checkout root.
fn folder_kind_at(folder: &Path, cwd: &Path) -> Result<(FolderKind, bool), String> {
    fs::read_dir(cwd).map_err(|e| format!("Cannot read the folder: {e}"))?;
    let out = enrollment_git(cwd)
        .args(["rev-parse", "--is-inside-work-tree", "--show-toplevel"])
        .output()
        .map_err(|e| format!("Cannot inspect the folder's Git state: {e}"))?;
    let unknown = "Cannot confirm that this folder is plain or inside a working Git checkout.";
    let checkout = if out.status.success() {
        let top = std::str::from_utf8(&out.stdout)
            .ok()
            .and_then(|text| text.strip_prefix("true\n"))
            .and_then(|text| text.strip_suffix('\n'))
            .map(Path::new)
            .filter(|top| folder.starts_with(top))
            .ok_or(unknown)?;
        Some(top)
    } else if out.stderr
        == b"fatal: not a git repository (or any of the parent directories): .git\n"
    {
        None
    } else {
        return Err(unknown.into());
    };
    for parent in folder.ancestors() {
        let scan = if parent == folder { cwd } else { parent };
        let dot_git = marker(&scan.join(".git"))?;
        if checkout == Some(parent) && dot_git.as_ref().is_some_and(|m| m.is_file() || m.is_dir()) {
            return Ok((FolderKind::Checkout, parent == folder));
        }
        // Git can skip broken metadata during discovery. Never treat such
        // a folder as plain or as a subfolder of a higher working checkout.
        if dot_git.is_some()
            || (marker(&scan.join("HEAD"))?.is_some()
                && (marker(&scan.join("objects"))?.is_some()
                    || marker(&scan.join("refs"))?.is_some()))
        {
            return Err(unknown.into());
        }
    }
    if checkout.is_none() {
        Ok((FolderKind::Plain, false))
    } else {
        Err(unknown.into())
    }
}

fn default_branch(root: &Path) -> Option<String> {
    run_git(&["symbolic-ref", "--quiet", "--short", "HEAD"], Some(root))
        .ok()
        .filter(|branch| !branch.is_empty())
}

/// Enroll an existing local folder as the project's working directory. The
/// folder needs no Git, and nothing in it changes.
pub fn locate(board: &Board, id: &str, directory: &str) -> Result<Project, GitProjectError> {
    let path = PathBuf::from(directory);
    if !path.is_dir() {
        return Err(GitProjectError::InvalidDirectory(
            "directory does not exist".to_string(),
        ));
    }
    let canonical = path
        .canonicalize()
        .map_err(|e| GitProjectError::InvalidDirectory(e.to_string()))?;
    // A folder with broken or unreadable Git data is still refused.
    if let Err(error) = run_git(&["rev-parse", "--git-dir"], Some(&canonical)) {
        if canonical.ancestors().any(|dir| dir.join(".git").exists()) {
            return Err(error);
        }
    }
    if !crate::folder_mode::has_git_base(&canonical) && crate::folder_mode::too_wide(&canonical) {
        return Err(GitProjectError::InvalidDirectory(TOO_WIDE.to_string()));
    }
    board
        .set_project_location(
            id,
            canonical.to_string_lossy().as_ref(),
            None,
            default_branch(&canonical).as_deref(),
        )
        .map_err(|err: BoardError| GitProjectError::Git(err.to_string()))
}

/// Enroll a checkout and store its one origin as the project's `git_url`.
/// The controller reads the URL from the checkout; the caller cannot supply a
/// different repository.
pub fn locate_recording_origin(
    board: &Board,
    id: &str,
    directory: &str,
) -> Result<Project, GitProjectError> {
    let refused = |reason: &str| GitProjectError::InvalidUrl(reason.to_string());
    let project = board
        .project(id)
        .map_err(|err| GitProjectError::Git(err.to_string()))?;
    let canonical = Path::new(directory)
        .canonicalize()
        .map_err(|err| GitProjectError::InvalidDirectory(err.to_string()))?;
    let path = canonical
        .to_str()
        .ok_or_else(|| GitProjectError::InvalidDirectory("the path is not UTF-8".into()))?;
    let mut candidate = project.clone();
    candidate.directory = Some(path.to_string());
    candidate.git_url = None;
    let origin = enrolled_origin(&candidate)
        .map_err(|err| refused(&err.to_string()))?
        .ok_or_else(|| refused("The directory is not a checkout root with an origin remote."))?
        .into_owned();
    let (origins, effective) = legacy_checkout_origins(&candidate).map_err(refused)?;
    if origins.iter().chain([&effective]).any(|url| *url != origin) {
        return Err(refused(
            "Git configuration rewrites or overrides the origin of this checkout.",
        ));
    }
    crate::plugin_package::validate_git_url(&origin)
        .map_err(|err| refused(&crate::plugin_package::error_message(err)))?;
    // Recording the origin of the same folder must not move the target branch
    // to the branch that happens to be checked out.
    candidate.default_branch = project
        .default_branch
        .filter(|_| project.directory == candidate.directory)
        .or_else(|| default_branch(&canonical));
    candidate.git_url = Some(origin);
    if crate::forge::Destination::from_project(&candidate).is_none() {
        return Err(refused(
            "Entropy cannot publish to this origin and branch. Use GitHub or GitLab over SSH, or HTTPS without a custom port. Connected forges do not support publication.",
        ));
    }
    board
        .set_project_location(
            id,
            path,
            candidate.git_url.as_deref(),
            candidate.default_branch.as_deref(),
        )
        .map_err(|err| GitProjectError::Git(err.to_string()))
}

/// Clone an SSH remote into the controller state directory and bind it to a
/// new project. A failure leaves no project and no checkout.
pub fn clone(board: &Board, name: &str, url: &str) -> Result<Project, GitProjectError> {
    clone_project(board, name, url, false)
}

/// Like [`clone`], for a command in a terminal: SSH can ask for a passphrase
/// there, and the operator can stop the clone.
pub fn clone_in_terminal(board: &Board, name: &str, url: &str) -> Result<Project, GitProjectError> {
    clone_project(board, name, url, true)
}

fn clone_project(
    board: &Board,
    name: &str,
    url: &str,
    terminal: bool,
) -> Result<Project, GitProjectError> {
    validate_ssh_url(url)?;
    if name.trim().is_empty() {
        return Err(GitProjectError::InvalidDirectory(
            "empty project name".to_string(),
        ));
    }
    // Before the project exists, so that an interrupt cannot end the command
    // between the creation and the cleanup.
    let interrupt = terminal.then(interrupt::Watch::start);
    let stopped = || interrupt.as_ref().is_some_and(interrupt::Watch::seen);
    let project = board
        .create_project(name)
        .map_err(|err| GitProjectError::Git(err.to_string()))?;
    let mut left = None;
    let cloned = if stopped() {
        Err(GitProjectError::Git("git clone did not start".into()))
    } else {
        clone_into(board, &project.id, url, terminal, &mut left)
    };
    cloned.map_err(|error| {
        let mut stays = Vec::new();
        if let Some(directory) = left {
            stays.push(format!("the directory {}", directory.display()));
        }
        if let Err(err) = board.delete_project(&project.id) {
            stays.push(format!("the project {name} ({}): {err}", project.id));
        }
        let stays = (!stays.is_empty()).then(|| format!("Remove by hand: {}.", stays.join(", ")));
        match (stopped(), stays) {
            (true, stays) => GitProjectError::Interrupted(
                stays.unwrap_or_else(|| "No project and no directory stay.".into()),
            ),
            (false, Some(stays)) => GitProjectError::Git(format!("{error}. {stays}")),
            (false, None) => error,
        }
    })
}

/// Ctrl+C in a terminal reaches this process, Git and SSH together. Git and
/// SSH stop; this process notes it and removes what it created.
#[cfg(any(target_os = "linux", target_os = "android"))]
mod interrupt {
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};

    static SEEN: AtomicBool = AtomicBool::new(false);

    extern "C" fn note(_: libc::c_int) {
        SEEN.store(true, Ordering::SeqCst);
    }

    pub(super) struct Watch {
        action: Option<libc::sigaction>,
        terminal: Option<(std::fs::File, libc::termios)>,
    }

    impl Watch {
        pub(super) fn start() -> Self {
            SEEN.store(false, Ordering::SeqCst);
            let terminal = std::fs::File::open("/dev/tty").ok().and_then(|tty| {
                // SAFETY: tcgetattr fills the structure for an open descriptor.
                let mut modes: libc::termios = unsafe { std::mem::zeroed() };
                let read = unsafe { libc::tcgetattr(tty.as_raw_fd(), &mut modes) } == 0;
                read.then_some((tty, modes))
            });
            // SAFETY: the handler only stores an atomic flag. A caught signal
            // has its default action again in a child process. An ignored
            // signal stays ignored.
            let action = unsafe {
                let mut old: libc::sigaction = std::mem::zeroed();
                let mut new: libc::sigaction = std::mem::zeroed();
                new.sa_sigaction = note as extern "C" fn(libc::c_int) as libc::sighandler_t;
                new.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut new.sa_mask);
                (libc::sigaction(libc::SIGINT, std::ptr::null(), &mut old) == 0
                    && old.sa_sigaction != libc::SIG_IGN
                    && libc::sigaction(libc::SIGINT, &new, std::ptr::null_mut()) == 0)
                    .then_some(old)
            };
            Self { action, terminal }
        }

        pub(super) fn seen(&self) -> bool {
            SEEN.load(Ordering::SeqCst)
        }
    }

    impl Drop for Watch {
        fn drop(&mut self) {
            // A prompt that was stopped can leave the echo off.
            if let Some((tty, modes)) = self.terminal.as_ref().filter(|_| self.seen()) {
                // SAFETY: the modes came from this terminal.
                unsafe { libc::tcsetattr(tty.as_raw_fd(), libc::TCSANOW, modes) };
            }
            if let Some(action) = &self.action {
                // SAFETY: this restores the action that was read before.
                unsafe { libc::sigaction(libc::SIGINT, action, std::ptr::null_mut()) };
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
mod interrupt {
    pub(super) struct Watch;

    impl Watch {
        pub(super) fn start() -> Self {
            Self
        }

        pub(super) fn seen(&self) -> bool {
            false
        }
    }
}

fn clone_into(
    board: &Board,
    id: &str,
    url: &str,
    terminal: bool,
    left: &mut Option<PathBuf>,
) -> Result<Project, GitProjectError> {
    let failed = |err: &dyn std::fmt::Display| GitProjectError::Git(err.to_string());
    // The board database is in the state directory.
    let database = board
        .conn_for_events()
        .map_err(|err| failed(&err))?
        .path()
        .map(PathBuf::from);
    let projects = database
        .as_deref()
        .and_then(Path::parent)
        .ok_or_else(|| failed(&"The board has no state directory."))?
        .join("projects");
    match crate::owner_only::create_dir(&projects, false) {
        Err(err) if err.kind() != std::io::ErrorKind::AlreadyExists => return Err(failed(&err)),
        _ => {}
    }
    let root = projects.join(id);
    clone_checkout(&root, url, terminal)
        .and_then(|()| {
            let branch = default_branch(&root);
            board
                .set_project_location(
                    id,
                    &root.to_string_lossy(),
                    Some(url.trim()),
                    branch.as_deref(),
                )
                .map_err(|err| failed(&err))
        })
        .inspect_err(|_| {
            if std::fs::remove_dir_all(&root).is_err() && root.exists() {
                *left = Some(root.clone());
            }
        })
}

/// The HTTP request waits for the clone, so it has a time limit.
const CLONE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

fn clone_checkout(root: &Path, url: &str, terminal: bool) -> Result<(), GitProjectError> {
    let mut command = std::process::Command::new("git");
    command
        .args(["clone", "--quiet", "--depth", "1", url])
        .arg(root);
    if terminal {
        // The same process group and terminal, so that a prompt can read.
        let status = command
            .stdout(Stdio::null())
            .status()
            .map_err(|err| GitProjectError::Git(format!("git clone: {err}")))?;
        return status
            .success()
            .then_some(())
            .ok_or_else(|| GitProjectError::Git("git clone did not succeed".into()));
    }
    let out = crate::experiments::process::bounded_output(command, 64 * 1024, CLONE_TIMEOUT)
        .map_err(|err| GitProjectError::Git(format!("git clone: {err}")))?;
    if !out.status.success() {
        return Err(GitProjectError::Git(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(())
}
