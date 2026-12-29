//! Signed-in Admin HTTP surface for project-scoped SSH connection profiles
//! (t_d3e5c97a). Profile operations resolve through the controller-owned
//! `ssh_projects::ProfileStore`; the agent-keys listing enumerates the
//! trusted controller SSH agent. No route runs a remote command. The
//! catalogue requires a signed-in Admin or Owner session even while
//! sign-in is off, so launch proofs, native credentials and scoped
//! service tokens are refused. Responses carry key references and public
//! material only, never a private key.

use super::{bad, not_found, ok, query_param_text, Api};
use crate::server::routes;
use crate::ssh_projects::{self, NewProfile};
use serde_json::json;

/// Scan body: the project bound to the profile. A `fingerprint` is
/// tolerated and ignored; a scan records the candidate the controller
/// observed and never trusts a caller-supplied key.
#[derive(serde::Deserialize)]
struct ScanRequest {
    project: String,
    #[serde(default, rename = "fingerprint")]
    _fingerprint: Option<String>,
}

/// Confirm body: the project and the exact `SHA256:` fingerprint the
/// operator read from the scanned candidate.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmRequest {
    project: String,
    fingerprint: String,
}

impl Api {
    /// The SSH profile store, opened once on first use from the controller
    /// state directory. Opening failures are cached and reported as 500.
    pub(super) fn ssh_store(&self) -> Result<&ssh_projects::ProfileStore, (u16, String)> {
        self.ssh_store_inner()
            .map_err(|err| (500, json!({"error": err}).to_string()))
    }

    pub(super) fn ssh_store_inner(&self) -> Result<&ssh_projects::ProfileStore, String> {
        self.controller.ssh_store()
    }

    /// True when at least one SSH profile is enrolled. Sign-in stays
    /// required while that holds; a store error fails closed.
    pub(super) fn ssh_profiles_enrolled(&self) -> Result<bool, String> {
        self.controller.ssh_profiles_enrolled()
    }

    /// Refuse anything that is not an existing project, so a profile can
    /// never be bound to a project the board does not know.
    pub(super) fn ssh_require_project(&self, project: &str) -> Result<(), (u16, String)> {
        match self.controller.board.project(project) {
            Ok(_) => Ok(()),
            Err(crate::board::BoardError::NotFound(_)) => Err(not_found("Project not found.")),
            Err(err) => Err((500, json!({"error": err.to_string()}).to_string())),
        }
    }

    pub(super) fn handle_ssh(&self, op: routes::Ssh, call: &routes::Call<'_>) -> (u16, String) {
        use routes::Ssh::*;
        let result = (|| -> Result<(u16, String), (u16, String)> {
            Ok(match op {
                GetProfiles => {
                    let project = query_param_text(call.path, "project")
                        .filter(|project| !project.is_empty())
                        .ok_or_else(|| bad("The project query parameter is required."))?;
                    self.ssh_require_project(&project)?;
                    ok(json!(self
                        .ssh_store()?
                        .list(Some(&project))
                        .map_err(|err| bad(&err))?))
                }
                PostProfiles => {
                    let input: NewProfile =
                        serde_json::from_str(call.body).map_err(|err| bad(&err.to_string()))?;
                    self.ssh_require_project(&input.project_id)?;
                    let profile = self.ssh_store()?.enroll(input).map_err(|err| bad(&err))?;
                    (201, json!(profile).to_string())
                }
                PostProfilesIdScan => {
                    let request: ScanRequest =
                        serde_json::from_str(call.body).map_err(|err| bad(&err.to_string()))?;
                    self.ssh_require_project(&request.project)?;
                    ok(json!(self
                        .ssh_store()?
                        .scan(&request.project, &call.parts[3])
                        .map_err(|err| bad(&err))?))
                }
                PostProfilesIdConfirm => {
                    let request: ConfirmRequest =
                        serde_json::from_str(call.body).map_err(|err| bad(&err.to_string()))?;
                    self.ssh_require_project(&request.project)?;
                    ok(json!(self
                        .ssh_store()?
                        .confirm(&request.project, &call.parts[3], &request.fingerprint)
                        .map_err(|err| bad(&err))?))
                }
                PostKeysGenerate => {
                    let generated = self.ssh_store()?.generate_key().map_err(|err| bad(&err))?;
                    (201, json!(generated).to_string())
                }
                GetKeys => ok(json!(self.ssh_installed_key_names()?)),
                GetAgentKeys => ok(json!(crate::ssh_projects::ProfileStore::list_agent_keys())),
                PostProvision => self.ssh_workspace_provision(call),
                PostBrowse => self.ssh_workspace_browse(call),
                PostCheckout => self.ssh_checkout(call),
                PostLocation => self.ssh_workspace_location(call),
                GetGitCredentials
                | PostGitCredentials
                | PostGitCredentialsIdApprovePush
                | DeleteGitCredentialsId => self.handle_ssh_git_credentials(op, call),
            })
        })();
        match result {
            Ok(response) => response,
            Err((status, body)) => (status, body),
        }
    }

    /// Installed controller key references (names only), sorted. Public-key
    /// sidecars, staging dotfiles and directories are excluded; no key
    /// material is ever returned. A missing folder lists as empty.
    fn ssh_installed_key_names(&self) -> Result<Vec<String>, (u16, String)> {
        let dir = self.controller.dir.join("ssh-keys");
        let mut names = Vec::new();
        match std::fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let Ok(name) = entry.file_name().into_string() else {
                        continue;
                    };
                    if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                        continue;
                    }
                    if installed_key_name(&name) {
                        names.push(name);
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(bad(&err.to_string())),
        }
        names.sort();
        Ok(names)
    }
}

/// A name the profile store would accept as an installed key reference: the
/// character policy of generated keys, without `.pub` sidecars or dotfiles.
fn installed_key_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.starts_with('.')
        && !name.ends_with(".pub")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
