//! Signed-in Admin HTTP surface for repository-scoped Git credential
//! grants (t_f845ff7c). One grant binds one validated repository URL to
//! one controller-managed mechanism: a scoped HTTPS token sealed with the
//! encrypted secret store, or a dedicated pinned SSH deploy key. Every
//! listing and response carries grant metadata only — never a token, never
//! key material. Push needs an explicit approval route per grant.
//!
//! The [`ssh_git_auth_env`](Api::ssh_git_auth_env) hook is the typed
//! integration point for remote Git operations: it resolves the trusted
//! credential for one project and repository URL and returns the
//! Git authentication environment for a controller-side Git subprocess.
//! It fails closed: no grant, a revoked secret, a broken key file or a
//! push without approval is an error, never an unsafe fallback. Routes
//! never echo the resolved value; logs use its redacted rendering.

use super::{bad, ok, query_param_text, Api};
use crate::server::routes;
use crate::ssh_projects::git_auth::GitAuthEnv;
use crate::ssh_projects::git_credentials::{GitCredentialStore, GitPurpose};
use serde::Deserialize;
use serde_json::json;

/// New-grant body: the project and repository URL, the mechanism name
/// (`https_token` or `deploy_key`) and the mechanism's own fields.
/// Unknown fields are refused; the wire shape is closed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewCredentialRequest {
    project: String,
    repo_url: String,
    mechanism: String,
    /// HTTPS token only: fixed token username; the default applies when
    /// absent.
    #[serde(default)]
    username: Option<String>,
    /// HTTPS token only: the secret value; never echoed back.
    #[serde(default)]
    token: Option<String>,
    /// Deploy key only: an installed controller key reference.
    #[serde(default)]
    key_ref: Option<String>,
}

impl Api {
    /// The credential grant store, opened once on first use from the
    /// controller state directory with the controller's encrypted secret
    /// store. Opening failures are cached and reported as 500.
    pub(super) fn ssh_git_store(&self) -> Result<&GitCredentialStore, (u16, String)> {
        self.ssh_git_store_inner()
            .map_err(|err| (500, json!({"error": err}).to_string()))
    }

    fn ssh_git_store_inner(&self) -> Result<&GitCredentialStore, String> {
        self.ssh_git_credentials
            .get_or_init(|| {
                // The profile store creates the `ssh-keys` folder the
                // grant store requires; opening it first is deliberate.
                self.ssh_store_inner()?;
                GitCredentialStore::open(&self.controller.dir, self.controller.secrets.clone())
            })
            .as_ref()
            .map_err(|err| err.clone())
    }

    pub(super) fn handle_ssh_git_credentials(
        &self,
        op: routes::Ssh,
        call: &routes::Call<'_>,
    ) -> (u16, String) {
        use routes::Ssh::*;
        let result = (|| -> Result<(u16, String), (u16, String)> {
            Ok(match op {
                GetGitCredentials => {
                    let project = query_param_text(call.path, "project")
                        .filter(|project| !project.is_empty())
                        .ok_or_else(|| bad("The project query parameter is required."))?;
                    self.ssh_require_project(&project)?;
                    ok(json!(self
                        .ssh_git_store()?
                        .list(Some(&project))
                        .map_err(|err| bad(&err))?))
                }
                PostGitCredentials => {
                    let request: NewCredentialRequest =
                        serde_json::from_str(call.body).map_err(|err| bad(&err.to_string()))?;
                    self.ssh_require_project(&request.project)?;
                    let store = self.ssh_git_store()?;
                    let grant = match request.mechanism.as_str() {
                        "https_token" => {
                            let token = request
                                .token
                                .as_deref()
                                .filter(|token| !token.is_empty())
                                .ok_or_else(|| bad("An HTTPS token grant needs a token."))?;
                            store
                                .grant_https_token(
                                    &request.project,
                                    &request.repo_url,
                                    request.username.as_deref(),
                                    token,
                                )
                                .map_err(|err| bad(&err))?
                        }
                        "deploy_key" => {
                            let key_ref = request
                                .key_ref
                                .as_deref()
                                .filter(|key| !key.is_empty())
                                .ok_or_else(|| bad("A deploy-key grant needs a key reference."))?;
                            store
                                .grant_deploy_key(&request.project, &request.repo_url, key_ref)
                                .map_err(|err| bad(&err))?
                        }
                        other => {
                            return Err(bad(&format!(
                                "The mechanism must be https_token or deploy_key, not {other}."
                            )))
                        }
                    };
                    (201, json!(grant).to_string())
                }
                PostGitCredentialsIdApprovePush => {
                    let grant = self
                        .ssh_git_store()?
                        .approve_push(&self.ssh_git_project_of(call)?, call.parts[3])
                        .map_err(|err| bad(&err))?;
                    ok(json!(grant))
                }
                DeleteGitCredentialsId => {
                    let project = self.ssh_git_project_of(call)?;
                    self.ssh_git_store()?
                        .revoke(&project, call.parts[3])
                        .map_err(|err| bad(&err))?;
                    ok(json!({"revoked": true, "id": call.parts[3]}))
                }
                _ => unreachable!(),
            })
        })();
        match result {
            Ok(response) => response,
            Err((status, body)) => (status, body),
        }
    }

    /// The project a `{id}` grant route is scoped to. The path template
    /// carries no project, so the route family reuses the `project` query
    /// parameter; a missing or unknown project is refused before any
    /// mutation.
    fn ssh_git_project_of(&self, call: &routes::Call<'_>) -> Result<String, (u16, String)> {
        let project = query_param_text(call.path, "project")
            .filter(|project| !project.is_empty())
            .ok_or_else(|| bad("The project query parameter is required."))?;
        self.ssh_require_project(&project)?;
        Ok(project)
    }

    /// Resolve the trusted credential for one project and repository URL
    /// and return the Git authentication environment for one
    /// controller-side Git subprocess. Fails closed when the store, the
    /// secret, the key file or the push approval is missing; the value is
    /// for the subprocess environment only and its redacted rendering is
    /// the only log-safe form. The parent wires this into the remote Git
    /// operations; it has no route of its own yet.
    #[allow(dead_code)]
    pub(super) fn ssh_git_auth_env(
        &self,
        project: &str,
        repo_url: &str,
        purpose: GitPurpose,
    ) -> Result<GitAuthEnv, (u16, String)> {
        self.ssh_require_project(project)?;
        let store = self.ssh_git_store()?;
        let credential = store
            .resolve(project, repo_url, purpose)
            .map_err(|err| bad(&err))?;
        GitAuthEnv::from_credential(&credential).map_err(|err| bad(&err))
    }
}
