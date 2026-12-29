//! POST /api/ssh/checkout (t_90b481d7, credentials wired by t_3b4f7000):
//! the explicit, signed-in admin remote clone and init. One approved call
//! creates one checkout under an already-selected remote parent through
//! the typed helper Git methods; nothing else runs on the host and no
//! command is arbitrary.
//!
//! The operation never attaches a project location: the separate location
//! approval stays required afterwards.
//!
//! Credentials: an optional explicit grant selection (`credential`) names
//! one stored grant bound to the exact clone URL. An HTTPS token grant
//! passes the scoped token through the helper protocol for that one
//! operation (child environment only, never persisted or logged). A
//! deploy-key grant uses the controller-signed transport: the controller
//! fetches through a transient bundle and the remote clones from it, so no
//! private key is transferred and no agent is forwarded. Without a
//! selection the remote host's own account credentials apply, as before.

use super::routes;
use super::ssh_workspace::canonical_remote_directory;
use super::{bad, ok, Api};
use crate::remote_helper::git::HttpsCredential;
use crate::remote_helper::HelperError;
use crate::ssh_projects::git_credentials::{GitPurpose, ResolvedCredential};
use serde::Deserialize;
use serde_json::json;

/// The checkout request body. Unknown fields are refused: the wire shape is
/// closed.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckoutRequest {
    project: String,
    profile_id: String,
    /// The absolute canonical remote parent that already exists; the new
    /// checkout is created under it.
    directory: String,
    /// `clone` or `init`; anything else is refused.
    action: String,
    /// The folder name to create under the parent.
    name: String,
    /// Required for `clone`, refused for `init`.
    url: Option<String>,
    /// Explicit admin selection of one stored credential grant for the
    /// clone URL; absent means the remote host's own credentials.
    #[serde(default)]
    credential: Option<String>,
    /// Explicit approval; only `true` creates anything.
    approved: bool,
}

impl Api {
    pub(super) fn ssh_checkout(&self, call: &routes::Call<'_>) -> (u16, String) {
        let request: CheckoutRequest = match serde_json::from_str(call.body) {
            Ok(request) => request,
            Err(err) => return bad(&err.to_string()),
        };
        if !request.approved {
            return bad("An explicit approval is required to create the remote checkout.");
        }
        if let Err(refusal) = self.ssh_require_project(&request.project) {
            return refusal;
        }
        if !canonical_remote_directory(&request.directory) {
            return bad("The directory must be an absolute canonical remote path.");
        }
        if !matches!(request.action.as_str(), "clone" | "init") {
            return bad("The action must be clone or init.");
        }
        match (request.action.as_str(), request.url.as_deref()) {
            ("clone", Some(url)) if !url.trim().is_empty() => {}
            ("clone", _) => return bad("A clone requires a repository URL."),
            ("init", Some(_)) => return bad("An init does not take a URL."),
            ("init", None) => {}
            _ => unreachable!(),
        }
        let CheckoutRequest {
            project,
            profile_id,
            directory,
            action,
            name,
            url,
            credential,
            approved: _,
        } = request;
        // The explicit grant selection is bound to the exact URL and
        // resolved for fetch before anything runs on the host.
        let credential = match resolve_checkout_credential(
            self,
            &project,
            url.as_deref(),
            credential.as_deref(),
        ) {
            Ok(credential) => credential,
            Err(refusal) => return refusal,
        };
        // The typed helper methods are the only remote operations; the parent
        // must already exist, and the helper refuses a non-empty target.
        let outcome = self.ssh_with_session(
            &project,
            &profile_id,
            |client| client.select_root(&directory),
            move |client, selection| {
                let path = match action.as_str() {
                    "clone" => {
                        let url = url.as_deref().unwrap();
                        clone_with_credential(
                            client,
                            selection.root.as_str(),
                            url,
                            &name,
                            credential.as_ref(),
                        )?
                    }
                    _ => client.git_init(&selection.root, &name)?,
                };
                Ok(json!({"directory": path, "checkout": true}))
            },
        );
        match outcome {
            Ok(value) => ok(value),
            Err(refusal) => refusal,
        }
    }
}

/// Resolve the optional explicit grant selection: the grant must exist in
/// the project and be bound to the exact clone URL, and the credential
/// resolves for fetch. Nothing falls back to another mechanism.
fn resolve_checkout_credential(
    api: &Api,
    project: &str,
    url: Option<&str>,
    selection: Option<&str>,
) -> Result<Option<ResolvedCredential>, (u16, String)> {
    let Some(selection) = selection else {
        return Ok(None);
    };
    let url = url.ok_or_else(|| bad("A credential selection requires a repository URL."))?;
    let store = api.ssh_git_store()?;
    let grant = store.get(project, selection).map_err(|err| bad(&err))?;
    if grant.repo_url != url {
        return Err(bad(
            "The selected credential is not bound to this repository URL.",
        ));
    }
    store
        .resolve(project, url, GitPurpose::Fetch)
        .map(Some)
        .map_err(|err| bad(&err))
}

/// Clone with the resolved credential: a scoped token travels through the
/// helper protocol for one operation. Do not fall back to a local clone
/// or copy a deploy key when remote signing is unavailable.
fn clone_with_credential(
    client: &mut super::ssh_workspace::HelperClient,
    root: &str,
    url: &str,
    name: &str,
    credential: Option<&ResolvedCredential>,
) -> Result<String, HelperError> {
    match credential {
        Some(ResolvedCredential::HttpsToken { username, token }) => client.git_clone(
            root,
            url,
            Some(name),
            Some(&HttpsCredential {
                username: username.clone(),
                token: token.clone(),
            }),
        ),
        Some(_) => Err(HelperError::new(
            "forbidden",
            "Remote deploy-key signing is unavailable.",
        )),
        None => client.git_clone(root, url, Some(name), None),
    }
}
