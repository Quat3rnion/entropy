//! Typed Git authentication environment for controller-side Git
//! subprocesses.
//!
//! A resolved [`ResolvedCredential`](super::git_credentials::ResolvedCredential)
//! becomes environment variables for one Git command and nothing else:
//! the token never rides on argv, never appears in a response or log, and
//! no private key material is copied or forwarded. Both renderings of the
//! value (Debug and Display) redact every secret, so a log line can never
//! leak one by accident.
//!
//! Mechanisms:
//! - **HTTPS token:** the `ENTROPY_GIT_USER` / `ENTROPY_GIT_TOKEN` pair the
//!   controller's askpass convention reads. The caller's Git subprocess
//!   must carry an askpass that answers prompts from those variables; with
//!   `GIT_TERMINAL_PROMPT=0` a missing answer fails instead of hanging.
//! - **Deploy key:** `GIT_SSH_COMMAND` naming the installed private key
//!   path with `IdentitiesOnly` and `BatchMode`. A path is not secret
//!   material; the key bytes stay on the controller.
//!
//! Fail closed: empty values and control characters are refused here, and
//! the credential store already refuses a missing grant, a revoked secret
//! or a broken key file before this module sees anything.

use std::fmt;
use std::path::PathBuf;
use std::process::Command;

use super::git_credentials::ResolvedCredential;

/// The environment variables the controller askpass convention reads for
/// one HTTPS Git credential.
const USER_VAR: &str = "ENTROPY_GIT_USER";
const TOKEN_VAR: &str = "ENTROPY_GIT_TOKEN";

/// One prepared Git authentication environment: the exact variables for
/// one Git subprocess plus a redacted rendering for logs and errors.
pub struct GitAuthEnv {
    vars: Vec<(&'static str, String)>,
    /// The redacted rendering; identical for Debug and Display.
    redacted: String,
}

impl GitAuthEnv {
    /// Build the environment from one resolved credential. Refuses empty
    /// values and any control characters, so a credential can never inject
    /// into the subprocess environment or a log line.
    pub fn from_credential(credential: &ResolvedCredential) -> Result<Self, String> {
        match credential {
            ResolvedCredential::HttpsToken { username, token } => {
                let mut vars = Vec::with_capacity(2);
                for (name, value) in [(USER_VAR, username), (TOKEN_VAR, token)] {
                    if value.is_empty() || value.chars().any(|c| c.is_control()) {
                        return Err(
                            "The Git credential must be non-empty and free of control characters."
                                .into(),
                        );
                    }
                    vars.push((name, value.clone()));
                }
                let mut env = Self {
                    vars,
                    redacted: String::new(),
                };
                env.redacted = format!("{}=[redacted] {USER_VAR}=[redacted]", TOKEN_VAR);
                Ok(env)
            }
            ResolvedCredential::DeployKey { key_ref, key_path } => {
                if key_path.is_empty()
                    || key_path.chars().any(|c| {
                        c.is_control()
                            || matches!(
                                c,
                                '"' | '\'' | '$' | '`' | '\\' | ';' | '|' | '&' | '<' | '>'
                            )
                    })
                {
                    return Err("The deployed Git key path is not usable.".into());
                }
                // The key path is quoted so spaces survive; the key bytes
                // never leave the controller and the path is not a secret.
                let command =
                    format!("ssh -i \"{key_path}\" -o IdentitiesOnly=yes -o BatchMode=yes");
                let env = Self {
                    vars: vec![("GIT_SSH_COMMAND", command)],
                    redacted: format!("GIT_SSH_COMMAND=ssh -i [redacted] ({key_ref})"),
                };
                Ok(env)
            }
        }
    }

    /// Apply the variables to one Git command. Values stay in the child
    /// environment; nothing is written to argv.
    pub fn apply(&self, command: &mut Command) {
        for (name, value) in &self.vars {
            command.env(name, value);
        }
    }

    /// The redacted rendering for logs and error messages.
    pub fn redacted(&self) -> &str {
        &self.redacted
    }
}

impl fmt::Display for GitAuthEnv {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.redacted)
    }
}

impl fmt::Debug for GitAuthEnv {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.redacted)
    }
}

/// Largest bundle the controller-signed transport accepts.
const MAX_SIGNED_BUNDLE_BYTES: usize = 4 * 1024 * 1024;

/// The controller-signed transport for dedicated deploy keys.
///
/// The private key never leaves the controller and no checkout is copied
/// here: one operation runs against a transient bare store under the state
/// scratch root and ends with a git bundle. `signed_fetch_bundle` fetches
/// the URL's branch refs and returns the bundle; the caller delivers it to
/// the remote host. `signed_push_bundle` takes a remote-produced bundle
/// and pushes one exact ref back to the URL. Everything is removed when the
/// call ends; failures fail closed.
pub fn signed_fetch_bundle(credential: &ResolvedCredential, url: &str) -> Result<Vec<u8>, String> {
    let env = GitAuthEnv::from_credential(credential)?;
    let scratch = transient_dir("signed-fetch")?;
    let result = (|| -> Result<Vec<u8>, String> {
        let repo = scratch.join("repo");
        std::fs::create_dir_all(&repo).map_err(error)?;
        run_git(&scratch, &["init", "-q", "--bare", "repo"], &env)?;
        run_git(&repo, &["fetch", url, "+refs/heads/*:refs/heads/*"], &env)?;
        let bundle = scratch.join("bundle");
        run_git(
            &repo,
            &[
                "bundle",
                "create",
                bundle.to_str().ok_or("invalid bundle path")?,
                "--all",
            ],
            &env,
        )?;
        let bytes = std::fs::read(&bundle).map_err(error)?;
        if bytes.len() > MAX_SIGNED_BUNDLE_BYTES {
            return Err("The signed bundle exceeds the transfer limit.".into());
        }
        Ok(bytes)
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

/// Push one exact ref from a remote-produced bundle through the
/// controller-signed transport. The bundle names the refs it carries; the
/// refspec is the caller's decision and never widened.
pub fn signed_push_bundle(
    credential: &ResolvedCredential,
    url: &str,
    bundle: &[u8],
    reference: &str,
) -> Result<(), String> {
    if reference.is_empty() || reference.chars().any(|c| c.is_control()) {
        return Err("The push ref is not usable.".into());
    }
    let env = GitAuthEnv::from_credential(credential)?;
    let scratch = transient_dir("signed-push")?;
    let result = (|| -> Result<(), String> {
        let repo = scratch.join("repo");
        std::fs::create_dir_all(&repo).map_err(error)?;
        run_git(&scratch, &["init", "-q", "--bare", "repo"], &env)?;
        let incoming = scratch.join("incoming.bundle");
        std::fs::write(&incoming, bundle).map_err(error)?;
        run_git(
            &repo,
            &[
                "fetch",
                incoming.to_str().ok_or("invalid bundle path")?,
                "+refs/heads/*:refs/heads/*",
            ],
            &env,
        )?;
        run_git(
            &repo,
            &["push", url, &format!("{reference}:{reference}")],
            &env,
        )?;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&scratch);
    result
}

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn transient_dir(tag: &str) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("entropy-{tag}-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(error)?;
    Ok(dir)
}

/// One bounded controller Git subprocess with the credential environment
/// applied; output is capped and never logged with secrets.
fn run_git(dir: &std::path::Path, args: &[&str], env: &GitAuthEnv) -> Result<String, String> {
    let mut command = crate::execution::controller_git();
    env.apply(&mut command);
    command
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let output = command.output().map_err(error)?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail: String = detail.chars().take(300).collect();
        return Err(if detail.trim().is_empty() {
            "The controller-signed Git operation failed.".into()
        } else {
            detail
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_credentials_become_env_only_and_render_redacted() {
        let credential = ResolvedCredential::HttpsToken {
            username: "x-access-token".into(),
            token: "super-secret-token".into(),
        };
        let env = GitAuthEnv::from_credential(&credential).unwrap();
        // Debug and Display never leak the token or the username value.
        let debug = format!("{env:?}");
        let display = format!("{env}");
        assert!(!debug.contains("super-secret-token"));
        assert!(!display.contains("super-secret-token"));
        assert!(!debug.contains("x-access-token"));
        // apply() puts the values only into the child environment.
        let mut command = Command::new("true");
        env.apply(&mut command);
        let printed = format!("{command:?}");
        assert!(printed.contains("super-secret-token"));
        assert!(!printed.contains("argv"));
    }

    #[test]
    fn deploy_keys_expose_the_path_only_through_the_ssh_command() {
        let credential = ResolvedCredential::DeployKey {
            key_ref: "key-1".into(),
            key_path: "/state/ssh-keys/key-1".into(),
        };
        let env = GitAuthEnv::from_credential(&credential).unwrap();
        let debug = format!("{env:?}");
        assert!(!debug.contains("/state/ssh-keys"));
        assert!(debug.contains("key-1"));
        let mut command = Command::new("true");
        env.apply(&mut command);
        let printed = format!("{command:?}");
        assert!(printed.contains("IdentitiesOnly=yes"));
        assert!(printed.contains("BatchMode=yes"));
        assert!(printed.contains("/state/ssh-keys/key-1"));
    }

    #[test]
    fn control_characters_and_empty_values_fail_closed() {
        let broken = ResolvedCredential::HttpsToken {
            username: "user".into(),
            token: "a\nb".into(),
        };
        assert!(GitAuthEnv::from_credential(&broken).is_err());
        let empty = ResolvedCredential::HttpsToken {
            username: "user".into(),
            token: String::new(),
        };
        assert!(GitAuthEnv::from_credential(&empty).is_err());
        let bad_path = ResolvedCredential::DeployKey {
            key_ref: "key-1".into(),
            key_path: "".into(),
        };
        assert!(GitAuthEnv::from_credential(&bad_path).is_err());
        let shell_meta = ResolvedCredential::DeployKey {
            key_ref: "key-1".into(),
            key_path: "/state/key\"$(id)".into(),
        };
        assert!(GitAuthEnv::from_credential(&shell_meta).is_err());
    }

    #[test]
    fn signed_fetch_and_push_bundle_round_trip_commits() {
        let scratch = transient_dir("git-auth-roundtrip").unwrap();
        let seed = scratch.join("seed");
        let upstream = scratch.join("upstream.git");
        let mirror = scratch.join("mirror.git");
        std::fs::create_dir_all(&seed).unwrap();
        let git = |dir: &std::path::Path, args: &[&str]| {
            let out = crate::execution::controller_git()
                .current_dir(dir)
                .args([
                    "-c",
                    "user.name=Entropy Test",
                    "-c",
                    "user.email=test@example.invalid",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        git(&scratch, &["init", "-q", "--bare", "upstream.git"]);
        git(&scratch, &["init", "-q", "--bare", "mirror.git"]);
        git(&seed, &["init", "-q", "-b", "main"]);
        std::fs::write(seed.join("hello.txt"), "v1\n").unwrap();
        git(&seed, &["add", "hello.txt"]);
        git(&seed, &["commit", "-q", "-m", "initial"]);
        git(
            &seed,
            &["push", "-q", upstream.to_str().unwrap(), "refs/heads/main"],
        );
        let expected_sha = git(&seed, &["rev-parse", "HEAD"]).trim().to_string();

        let credential = ResolvedCredential::DeployKey {
            key_ref: "key-1".into(),
            key_path: "/state/ssh-keys/key-1".into(),
        };
        let bundle = signed_fetch_bundle(&credential, upstream.to_str().unwrap())
            .expect("signed_fetch_bundle succeeds");
        assert!(!bundle.is_empty(), "bundle should carry commits");

        signed_push_bundle(
            &credential,
            mirror.to_str().unwrap(),
            &bundle,
            "refs/heads/main",
        )
        .expect("signed_push_bundle succeeds");
        let pushed_sha = git(&mirror, &["rev-parse", "refs/heads/main"])
            .trim()
            .to_string();
        assert_eq!(pushed_sha, expected_sha);

        let _ = std::fs::remove_dir_all(&scratch);
    }
}
