//! Typed Git operations served by [`super::HelperServer`] over the helper
//! protocol. Every command runs `git` with an argument vector in the
//! selected root; no shell is involved. Reads are bounded by their own
//! limits (log pages clamp to 200 commits, commit diffs to the local caps)
//! and clone/init add a wall-clock cap. Writes are the explicit,
//! non-destructive set the project's Git page offers: branch create,
//! create-and-switch, switch and delete, and stash push/apply/pop/drop.
//!
//! Clone and init accept validated repository URLs only (no credentials in
//! the URL, no control characters); the remote host's own account
//! credentials are used and never forwarded from the controller. Terminal
//! prompts are disabled, so a credential that needs input fails instead of
//! hanging the helper.

use super::HelperError;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Largest stdout kept from one git command; the rest is drained and dropped.
const MAX_GIT_OUTPUT: usize = 1024 * 1024;
/// Largest stderr kept from one git command.
const MAX_STDERR: usize = 64 * 1024;
/// Longest accepted clone URL.
const MAX_URL: usize = 1024;
/// Longest accepted folder name for clone/init.
const MAX_NAME: usize = 200;
/// Wall-clock cap for clone and init.
const CLONE_TIMEOUT: Duration = Duration::from_secs(300);
/// Largest bundle the controller transfers in one direction.
const MAX_BUNDLE_BYTES: usize = 4 * 1024 * 1024;
/// Default log page size.
const DEFAULT_LOG_LIMIT: u64 = 50;

/// Per-file stats and the bounded patch of one commit, the wire form of
/// `git_timeline::commit_diff`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CommitDiff {
    pub sha: String,
    pub files: Vec<Value>,
    pub truncated: bool,
    pub patch: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RootReq {
    #[allow(dead_code)]
    root: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogReq {
    #[allow(dead_code)]
    root: String,
    branch: Option<String>,
    first_parent: Option<bool>,
    limit: Option<u64>,
    since: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileHistoryReq {
    #[allow(dead_code)]
    root: String,
    path: String,
    limit: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommitReq {
    #[allow(dead_code)]
    root: String,
    sha: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NameReq {
    #[allow(dead_code)]
    root: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StashPushReq {
    #[allow(dead_code)]
    root: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StashIndexReq {
    #[allow(dead_code)]
    root: String,
    index: u64,
}

/// Methods that work without an existing checkout in the selected root.
const NO_CHECKOUT: &[&str] = &[
    "git.clone",
    "git.init",
    "git.bundle_upload",
    "git.bundle_clone",
];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CloneReq {
    #[allow(dead_code)]
    root: String,
    url: String,
    name: Option<String>,
    /// Scoped HTTPS token the controller resolved for this exact URL.
    /// Never persisted and never logged; it only reaches the Git child
    /// environment through the throwaway askpass.
    #[serde(default)]
    credential: Option<HttpsCredential>,
}

/// One scoped HTTPS credential the controller passes for a single
/// operation: the fixed token username and the token itself. Only ever
/// applied to one Git child environment; the helper never stores it.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpsCredential {
    pub username: String,
    pub token: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FetchReq {
    #[allow(dead_code)]
    root: String,
    url: String,
    #[serde(default)]
    credential: Option<HttpsCredential>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PushReq {
    #[allow(dead_code)]
    root: String,
    url: String,
    /// The exact ref to push; the controller decides it, the remote host
    /// cannot widen it.
    r#ref: String,
    #[serde(default)]
    credential: Option<HttpsCredential>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleCreateReq {
    #[allow(dead_code)]
    root: String,
    /// The exact ref to bundle for the controller-signed push.
    r#ref: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleUploadReq {
    #[allow(dead_code)]
    root: String,
    /// Absolute canonical path inside the selected root.
    path: String,
    /// Base64 bundle bytes.
    data: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleFetchReq {
    #[allow(dead_code)]
    root: String,
    /// Absolute canonical path of an uploaded controller bundle.
    bundle: String,
    /// Refspec the controller chose for the signed fetch.
    r#refspec: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BundleCloneReq {
    #[allow(dead_code)]
    root: String,
    /// Absolute canonical path of an uploaded controller bundle.
    bundle: String,
    name: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InitReq {
    #[allow(dead_code)]
    root: String,
    name: Option<String>,
}

/// Serve one `git.*` request inside an already-resolved root. Every method
/// except the ones in [`NO_CHECKOUT`] needs an existing checkout; the helper
/// reports that honestly instead of letting git's own errors surface as
/// empty data.
pub fn dispatch(root: &Path, method: &str, params: &Value) -> Result<Value, HelperError> {
    if !NO_CHECKOUT.contains(&method) && !root.join(".git").exists() {
        return Err(HelperError::new(
            "not_found",
            "the selected folder is not a git checkout",
        ));
    }
    match method {
        "git.status" => {
            let _: RootReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let status = crate::gitlab::worktree_status(root).map_err(git_message)?;
            serde_json::to_value(status)
                .map_err(|err| HelperError::new("internal", err.to_string()))
        }
        "git.log" => {
            let input: LogReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let limit = input.limit.unwrap_or(DEFAULT_LOG_LIMIT).clamp(1, 200) as usize;
            let since = input.since.filter(|value| !value.trim().is_empty());
            let timeline = crate::git_timeline::timeline(
                root,
                input.branch.as_deref(),
                input.first_parent.unwrap_or(false),
                limit,
                since.as_deref(),
            )
            .map_err(git_view_error)?;
            serde_json::to_value(timeline)
                .map_err(|err| HelperError::new("internal", err.to_string()))
        }
        "git.file_history" => {
            let input: FileHistoryReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let limit = input.limit.unwrap_or(30).clamp(1, 100) as usize;
            let rows = crate::git_timeline::file_history(root, &input.path, limit)
                .map_err(git_view_error)?;
            serde_json::to_value(rows).map_err(|err| HelperError::new("internal", err.to_string()))
        }
        "git.branches" => {
            let _: RootReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let branches = crate::git_timeline::branches(root).map_err(git_view_error)?;
            serde_json::to_value(branches)
                .map_err(|err| HelperError::new("internal", err.to_string()))
        }
        "git.commit" => {
            let input: CommitReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let (files, patch) =
                crate::git_timeline::commit_diff(root, &input.sha).map_err(git_view_error)?;
            let diff = CommitDiff {
                sha: files
                    .get("sha")
                    .and_then(Value::as_str)
                    .unwrap_or(&input.sha)
                    .to_string(),
                files: files
                    .get("files")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default(),
                truncated: files
                    .get("truncated")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                patch,
            };
            serde_json::to_value(diff).map_err(|err| HelperError::new("internal", err.to_string()))
        }
        "git.stashes" => {
            let _: RootReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let stashes = crate::git_timeline::stashes(root).map_err(git_view_error)?;
            serde_json::to_value(stashes)
                .map_err(|err| HelperError::new("internal", err.to_string()))
        }
        "git.branch.create" => {
            let input: NameReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            crate::git_timeline::write::create_branch(root, &input.name).map_err(git_view_error)?;
            Ok(json!({}))
        }
        "git.branch.checkout_new" => {
            let input: NameReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            crate::git_timeline::write::checkout_new_branch(root, &input.name)
                .map_err(git_view_error)?;
            Ok(json!({}))
        }
        "git.branch.checkout" => {
            let input: NameReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            crate::git_timeline::write::checkout(root, &input.name).map_err(git_view_error)?;
            Ok(json!({}))
        }
        "git.branch.delete" => {
            let input: NameReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            crate::git_timeline::write::delete_branch(root, &input.name).map_err(git_view_error)?;
            Ok(json!({}))
        }
        "git.stash.push" => {
            let input: StashPushReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            crate::git_timeline::write::stash_push(root, &input.message).map_err(git_view_error)?;
            Ok(json!({}))
        }
        "git.stash.apply" => {
            let input: StashIndexReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            crate::git_timeline::write::stash_apply(root, input.index).map_err(git_view_error)?;
            Ok(json!({}))
        }
        "git.stash.pop" => {
            let input: StashIndexReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            crate::git_timeline::write::stash_pop(root, input.index).map_err(git_view_error)?;
            Ok(json!({}))
        }
        "git.stash.drop" => {
            let input: StashIndexReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            crate::git_timeline::write::stash_drop(root, input.index).map_err(git_view_error)?;
            Ok(json!({}))
        }
        "git.clone" => {
            let input: CloneReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let url = validate_repo_url(&input.url)?;
            let name = match &input.name {
                Some(name) => {
                    validate_folder_name(name)?;
                    name.clone()
                }
                None => derive_folder_name(&url)?,
            };
            reserve_target(root, &name)?;
            let credential = input.credential.as_ref().map(credential_env).transpose()?;
            run_git_with(
                root,
                &["clone", "--", &url, &name],
                CLONE_TIMEOUT,
                credential.as_ref(),
            )?;
            let path = std::fs::canonicalize(root.join(&name))
                .map_err(|_| HelperError::new("io", "the clone target disappeared"))?;
            Ok(json!({"path": path.to_string_lossy(), "name": name}))
        }
        "git.fetch" => {
            let input: FetchReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let url = validate_repo_url(&input.url)?;
            let credential = input.credential.as_ref().map(credential_env).transpose()?;
            run_git_with(
                root,
                &["fetch", "--", &url],
                CLONE_TIMEOUT,
                credential.as_ref(),
            )?;
            Ok(json!({}))
        }
        "git.push" => {
            let input: PushReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let url = validate_repo_url(&input.url)?;
            validate_git_ref(&input.r#ref)?;
            let credential = input.credential.as_ref().map(credential_env).transpose()?;
            run_git_with(
                root,
                &["push", "--", &url, &input.r#ref],
                CLONE_TIMEOUT,
                credential.as_ref(),
            )?;
            Ok(json!({}))
        }
        "git.bundle_create" => {
            let input: BundleCreateReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            validate_git_ref(&input.r#ref)?;
            let staging = root.join(format!(".bundle-{}", Uuid::new_v4()));
            let result = (|| -> Result<Value, HelperError> {
                run_git(
                    root,
                    &[
                        "bundle",
                        "create",
                        staging.to_str().ok_or_else(|| {
                            HelperError::new("io", "the bundle path is not valid UTF-8")
                        })?,
                        &input.r#ref,
                    ],
                    CLONE_TIMEOUT,
                )?;
                let bytes = std::fs::read(&staging)
                    .map_err(|err| HelperError::new("io", err.to_string()))?;
                if bytes.len() > MAX_BUNDLE_BYTES {
                    return Err(HelperError::new(
                        "invalid_request",
                        "the bundle exceeds the transfer limit",
                    ));
                }
                Ok(json!({"bundle": base64::engine::general_purpose::STANDARD.encode(bytes)}))
            })();
            let _ = std::fs::remove_file(&staging);
            result
        }
        "git.bundle_upload" => {
            let input: BundleUploadReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&input.data)
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            if bytes.len() > MAX_BUNDLE_BYTES {
                return Err(HelperError::new(
                    "invalid_request",
                    "the bundle exceeds the transfer limit",
                ));
            }
            let path = Path::new(&input.path);
            if !path.is_absolute() || !path.starts_with(root) {
                return Err(HelperError::new(
                    "invalid_request",
                    "the bundle path must be inside the selected root",
                ));
            }
            let staging = path.with_extension(format!("upload-{}", Uuid::new_v4()));
            std::fs::write(&staging, &bytes)
                .map_err(|err| HelperError::new("io", err.to_string()))?;
            std::fs::rename(&staging, path)
                .map_err(|err| HelperError::new("io", err.to_string()))?;
            Ok(json!({}))
        }
        "git.bundle_fetch" => {
            let input: BundleFetchReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            if input
                .r#refspec
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(HelperError::new(
                    "invalid_request",
                    "the refspec cannot contain whitespace",
                ));
            }
            run_git(
                root,
                &["fetch", "--", &input.bundle, &input.r#refspec],
                CLONE_TIMEOUT,
            )?;
            Ok(json!({}))
        }
        "git.bundle_clone" => {
            let input: BundleCloneReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let name = match &input.name {
                Some(name) => {
                    validate_folder_name(name)?;
                    name.clone()
                }
                None => {
                    return Err(HelperError::new(
                        "invalid_request",
                        "a folder name is required for a bundle clone",
                    ))
                }
            };
            reserve_target(root, &name)?;
            let result = run_git(root, &["clone", "--", &input.bundle, &name], CLONE_TIMEOUT);
            // The uploaded bundle is transient: remove it once it served.
            let _ = std::fs::remove_file(&input.bundle);
            let path = std::fs::canonicalize(root.join(&name))
                .map_err(|_| HelperError::new("io", "the clone target disappeared"))?;
            result?;
            Ok(json!({"path": path.to_string_lossy(), "name": name}))
        }
        "git.init" => {
            let input: InitReq = serde_json::from_value(params.clone())
                .map_err(|err| HelperError::new("invalid_request", err.to_string()))?;
            let name = match &input.name {
                Some(name) => {
                    validate_folder_name(name)?;
                    name.clone()
                }
                None => {
                    return Err(HelperError::new(
                        "invalid_request",
                        "a folder name is required for init",
                    ))
                }
            };
            reserve_target(root, &name)?;
            run_git(root, &["init", &name], CLONE_TIMEOUT)?;
            let path = std::fs::canonicalize(root.join(&name))
                .map_err(|_| HelperError::new("io", "the init target disappeared"))?;
            Ok(json!({"path": path.to_string_lossy(), "name": name}))
        }
        _ => Err(HelperError::new(
            "unknown_method",
            format!("the helper does not serve {method}"),
        )),
    }
}

fn git_view_error(err: crate::git_timeline::GitViewError) -> HelperError {
    match err {
        crate::git_timeline::GitViewError::NoDirectory => {
            HelperError::new("not_found", err.to_string())
        }
        crate::git_timeline::GitViewError::NotARepo(msg) => {
            HelperError::new("not_found", format!("not a git repository: {msg}"))
        }
        crate::git_timeline::GitViewError::Invalid(msg) => HelperError::new("invalid_request", msg),
        crate::git_timeline::GitViewError::Git(msg) => git_message(msg),
    }
}

fn git_message(msg: String) -> HelperError {
    if msg.contains("not a git repository") {
        return HelperError::new("not_found", "not a git repository");
    }
    HelperError::new("internal", msg)
}

/// A clone URL must follow the repository's own conventions: the SSH forms
/// validated by [`crate::git_projects::validate_ssh_url`] (scp-style
/// `git@host:path` and `ssh://host/path`, no shell metacharacters, no
/// embedded credentials) or a scoped HTTPS URL without credentials, query
/// or fragment. `file://`, `http://`, credential-bearing and malformed
/// URLs are refused before Git starts.
fn validate_repo_url(url: &str) -> Result<String, HelperError> {
    let invalid = |message: &str| HelperError::new("invalid_request", message);
    let url = url.trim();
    if url.is_empty() || url.len() > MAX_URL {
        return Err(invalid("the repository URL must be 1 to 1024 bytes"));
    }
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid("the repository URL cannot contain whitespace"));
    }
    if url.starts_with("https://") {
        return crate::git_projects::phone_endpoint(url)
            .map(|_| url.to_string())
            .map_err(|err| invalid(&err));
    }
    match crate::git_projects::validate_ssh_url(url) {
        Ok(()) => Ok(url.to_string()),
        Err(err) => Err(invalid(&err.to_string())),
    }
}

fn validate_folder_name(name: &str) -> Result<(), HelperError> {
    if name.is_empty()
        || name.len() > MAX_NAME
        || name == "."
        || name == ".."
        || name.starts_with('-')
        || name.contains('/')
        || name.contains('\\')
        || name.contains("..")
        || name.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(HelperError::new(
            "invalid_request",
            "the folder name must be one plain path component",
        ));
    }
    Ok(())
}

/// The folder a clone would create when no name is given: the last path
/// component of the URL, without a `.git` suffix.
fn derive_folder_name(url: &str) -> Result<String, HelperError> {
    let last = url.rsplit(['/', ':']).next().unwrap_or("");
    let name = last.strip_suffix(".git").unwrap_or(last);
    validate_folder_name(name)?;
    Ok(name.to_string())
}

/// Refuse to write into a target that exists and is not an empty folder.
fn reserve_target(root: &Path, name: &str) -> Result<(), HelperError> {
    let target = root.join(name);
    if target.symlink_metadata().is_ok() {
        let mut entries =
            std::fs::read_dir(&target).map_err(|err| HelperError::new("io", err.to_string()))?;
        let empty = target.is_dir() && entries.next().is_none();
        if !empty {
            return Err(HelperError::new(
                "conflict",
                "the target folder already exists and is not empty",
            ));
        }
    }
    Ok(())
}

/// Run git with an argument vector and a wall-clock cap. Output is drained
/// with a cap so a chatty command cannot block the helper; a timeout kills
/// the process.
fn run_git(dir: &Path, args: &[&str], timeout: Duration) -> Result<String, HelperError> {
    run_git_with(dir, args, timeout, None)
}

/// Refuse a ref that could widen the operation or confuse the parser:
/// non-empty, bounded, no whitespace or control characters, no leading dash.
fn validate_git_ref(reference: &str) -> Result<(), HelperError> {
    if reference.is_empty()
        || reference.len() > 256
        || reference.starts_with('-')
        || reference
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(HelperError::new(
            "invalid_request",
            "the ref must be one plain reference name",
        ));
    }
    Ok(())
}

/// One scoped HTTPS credential prepared for a single Git child: a
/// throwaway askpass script that reads the token from the child
/// environment, plus the two environment variables themselves. The script
/// holds no secret, the token never rides on argv, and the whole setup dies
/// with the process.
struct CredentialEnv {
    askpass: PathBuf,
    vars: Vec<(String, String)>,
}

impl Drop for CredentialEnv {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.askpass);
    }
}

fn credential_env(credential: &HttpsCredential) -> Result<CredentialEnv, HelperError> {
    let invalid = |message: &str| HelperError::new("invalid_request", message);
    if credential.username.is_empty() || credential.token.is_empty() {
        return Err(invalid("the HTTPS credential is not usable"));
    }
    if credential
        .username
        .chars()
        .chain(credential.token.chars())
        .any(|c| c.is_control())
    {
        return Err(invalid(
            "the HTTPS credential cannot contain control characters",
        ));
    }
    let script = "\
#!/bin/sh
case \"$1\" in
  Username*) printf '%s\\n' \"$ENTROPY_GIT_USER\" ;;
  Password*) printf '%s\\n' \"$ENTROPY_GIT_TOKEN\" ;;
  *) exit 1 ;;
esac
";
    let askpass = std::env::temp_dir().join(format!("entropy-git-askpass-{}", Uuid::new_v4()));
    std::fs::write(&askpass, script).map_err(|err| HelperError::new("io", err.to_string()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&askpass, std::fs::Permissions::from_mode(0o700))
            .map_err(|err| HelperError::new("io", err.to_string()))?;
    }
    Ok(CredentialEnv {
        vars: vec![
            (
                "GIT_ASKPASS".to_string(),
                askpass.to_string_lossy().into_owned(),
            ),
            ("ENTROPY_GIT_USER".to_string(), credential.username.clone()),
            ("ENTROPY_GIT_TOKEN".to_string(), credential.token.clone()),
        ],
        askpass,
    })
}

/// Run git with an argument vector, a wall-clock cap and an optional scoped
/// HTTPS credential. Output is drained with a cap so a chatty command
/// cannot block the helper; a timeout kills the process.
fn run_git_with(
    dir: &Path,
    args: &[&str],
    timeout: Duration,
    credential: Option<&CredentialEnv>,
) -> Result<String, HelperError> {
    let mut command = crate::execution::controller_git();
    if let Some(env) = credential {
        for (name, value) in &env.vars {
            command.env(name, value);
        }
    }
    let mut child = command
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| HelperError::new("io", err.to_string()))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let out_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut pipe = match stdout {
            Some(pipe) => pipe,
            None => return String::new(),
        };
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(count) if buf.len() < MAX_GIT_OUTPUT => {
                    buf.extend_from_slice(&chunk[..count]);
                }
                Ok(_) => {}
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    });
    // stderr is drained the same way but only a short tail is kept.
    let err_thread = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut pipe = match stderr {
            Some(pipe) => pipe,
            None => return String::new(),
        };
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    if buf.len() < MAX_STDERR {
                        buf.extend_from_slice(&chunk[..count]);
                    }
                }
            }
        }
        String::from_utf8_lossy(&buf).to_string()
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(HelperError::new(
                        "io",
                        "git did not finish in time; nothing was replayed",
                    ));
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                return Err(HelperError::new("io", err.to_string()));
            }
        }
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    if !status.success() {
        let detail = stderr.trim();
        let detail: String = detail.chars().take(400).collect();
        return Err(git_message(if detail.is_empty() {
            "git failed".to_string()
        } else {
            detail
        }));
    }
    Ok(stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_follow_the_repository_validation_conventions() {
        assert!(validate_repo_url("https://git.example.com/group/repo.git").is_ok());
        assert!(validate_repo_url("ssh://git@git.example.com/group/repo.git").is_ok());
        assert!(validate_repo_url("git@git.example.com:group/repo.git").is_ok());
        // file:// and http:// are refused in production.
        assert!(validate_repo_url("file:///srv/repo.git").is_err());
        assert!(validate_repo_url("http://git.example.com/repo.git").is_err());
        // Credentials and malformed URLs are refused.
        assert!(validate_repo_url("https://user:pass@git.example.com/r.git").is_err());
        assert!(validate_repo_url("ssh://git:secret@host/r.git").is_err());
        assert!(validate_repo_url("relative/path").is_err());
        assert!(validate_repo_url("https://host/with space.git").is_err());
        assert!(validate_repo_url("https://host/r.git?token=x").is_err());
        assert!(validate_repo_url("").is_err());
    }

    #[test]
    fn folder_names_are_single_plain_components() {
        assert!(validate_folder_name("repo").is_ok());
        for bad in ["", ".", "..", "-x", "a/b", "a..b", "with space"] {
            assert!(validate_folder_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_clone_folder_comes_from_the_url_path() {
        assert_eq!(
            derive_folder_name("https://host/group/repo.git").unwrap(),
            "repo"
        );
        assert_eq!(
            derive_folder_name("git@host:group/repo.git").unwrap(),
            "repo"
        );
        assert!(derive_folder_name("https://host/").is_err());
    }
}
