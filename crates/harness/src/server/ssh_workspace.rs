//! Controller SSH workspace session manager (t_47ae3c2b): the approved
//! helper install, the remote browse and the project location transitions.
//!
//! One bounded helper channel per project: the session is cached and reused
//! across calls, and a broken channel is evicted so the next call
//! reconnects. Inside the helper's reconnect window the same remote process
//! resumes (roots and terminals survive); after the window a fresh helper
//! starts. A failed call is never replayed: only the handshake, which has
//! no effects, may be retried once.
//!
//! The verified [`Installation`] from `provision::provision` is persisted
//! under the controller state directory and is the only way a profile gets
//! a session; nothing here runs a remote command outside the helper
//! protocol.

use super::routes;
use super::{bad, not_found, ok, Api};
use crate::board::{BoardError, LocationExpectation, LocationTarget, SshLocation};
use crate::remote_helper::{Client, HelperError, RootSelection};
use crate::ssh_projects::provision::{self, lock_lane, save_installation, Installation};
use serde::Deserialize;
use serde_json::json;
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

/// The typed client the session manager hands to callers.
pub(super) type HelperClient = Client<Box<dyn Read + Send>, Box<dyn Write + Send>>;

/// Wall-clock budget for one helper upload during provisioning.
const PROVISION_TRANSFER_TIMEOUT: Duration = Duration::from_secs(300);
/// Longest accepted remote directory.
const MAX_DIRECTORY: usize = 4096;

/// Install body: the explicit approval is the whole trust decision.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProvisionRequest {
    project: String,
    profile_id: String,
    approved: bool,
}

/// Browse body: an empty `directory` starts at the remote home.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BrowseRequest {
    project: String,
    profile_id: String,
    directory: String,
}

/// Location body: an explicit, guarded transition. `expected_ssh_location`
/// is the location the client last saw (null for the first attach) and
/// `expected_directory` the remote directory inside it; a mismatch is a
/// stale read and is refused.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LocationRequest {
    project: String,
    profile_id: Option<String>,
    directory: Option<String>,
    approved: bool,
    expected_directory: Option<String>,
    expected_ssh_location: Option<SshLocation>,
}

/// A remote directory that is already canonical: absolute, no empty, `.`,
/// `..` or `.git` segment, no backslash or NUL, no trailing slash. The
/// leading empty component of the absolute form is skipped, so the segment
/// policy matches `policy::canonical_path` for the remainder.
pub(super) fn canonical_remote_directory(directory: &str) -> bool {
    directory.starts_with('/')
        && !directory.ends_with('/')
        && directory.len() <= MAX_DIRECTORY
        && !directory.contains(['\\', '\0'])
        && directory
            .split('/')
            .skip(1)
            .all(|part| !part.is_empty() && part != "." && part != ".." && part != ".git")
}

fn load_installation(
    state: &Path,
    profile_id: &str,
) -> Result<Option<Installation>, (u16, String)> {
    if !provision::safe_profile_id(profile_id) {
        return Err(not_found("SSH profile not found."));
    }
    provision::load_installation(state, profile_id)
        .map_err(|err| (500, json!({"error": err}).to_string()))
}

/// Map a protocol failure to a refusal: a stable helper code decides the
/// status, and an opaque transport failure is a bad gateway, never a guess.
fn helper_refusal(err: HelperError) -> (u16, String) {
    let status = match err.code.as_str() {
        "not_found" => 404,
        "forbidden" => 403,
        "conflict" => 409,
        "overloaded" => 503,
        "invalid_request" => 400,
        _ => 502,
    };
    (status, json!({"error": err.to_string()}).to_string())
}

fn board_refusal(err: BoardError) -> (u16, String) {
    match err {
        BoardError::NotFound(_) => not_found(&err.to_string()),
        BoardError::LocationConflict(_) | BoardError::ProjectBusy(_) => {
            (409, json!({"error": err.to_string()}).to_string())
        }
        other => (500, json!({"error": other.to_string()}).to_string()),
    }
}

fn stale() -> (u16, String) {
    (
        409,
        json!({"error": "The remote location changed since it was read. Reload it before relocating."})
            .to_string(),
    )
}

impl Api {
    /// Run one guarded helper session for a project: the cached channel is
    /// reused when it binds the same profile, otherwise it is evicted and a
    /// fresh session is opened (the handshake alone may be retried once).
    /// `select` picks the root and `work` runs inside it. A broken channel
    /// (`io`) is evicted for the next call; the failed call is never replayed.
    pub(super) fn ssh_with_session<T, F, G>(
        &self,
        project: &str,
        profile_id: &str,
        select: F,
        work: G,
    ) -> Result<T, (u16, String)>
    where
        F: FnOnce(&mut HelperClient) -> Result<RootSelection, HelperError>,
        G: FnOnce(&mut HelperClient, &RootSelection) -> Result<T, HelperError>,
    {
        let store = self.ssh_store()?;
        match store.get(project, profile_id) {
            Ok(profile) if profile.pin.is_none() => {
                return Err((
                    409,
                    json!({"error": "An operator must confirm the SSH host key before connecting."})
                        .to_string(),
                ));
            }
            Ok(_) => {}
            Err(err) if err.starts_with("Profile not found") => {
                return Err(not_found("SSH profile not found."));
            }
            Err(err) => return Err((500, json!({"error": err}).to_string())),
        }
        let installation =
            load_installation(&self.controller.dir, profile_id)?.ok_or_else(|| {
                (
                    409,
                    json!({"error": "Provision the helper for this profile before connecting."})
                        .to_string(),
                )
            })?;
        // One lane per project serializes every session use: a second
        // request refuses instead of racing the single-client socket.
        let lane = self.controller.ssh_workspace.lane(project);
        let _lane = match lock_lane(&lane) {
            Some(guard) => guard,
            None => {
                return Err((
                    409,
                    json!({"error": "Another SSH workspace request is in flight for this project; retry shortly."})
                        .to_string(),
                ))
            }
        };
        let cached = self
            .controller
            .ssh_workspace
            .take(project, profile_id, &installation);
        let mut session = match cached {
            Some(session) => session,
            None => {
                // The handshake carries no effects, so one retry is safe;
                // the work itself is never replayed.
                let connected = provision::connect(&store, project, profile_id, &installation)
                    .or_else(|_| provision::connect(&store, project, profile_id, &installation));
                match connected {
                    Ok(session) => session,
                    Err(err) => {
                        self.controller
                            .ssh_workspace
                            .put(project, profile_id, installation, None);
                        return Err((502, json!({"error": err}).to_string()));
                    }
                }
            }
        };
        let outcome =
            select(&mut session.client).and_then(|selection| work(&mut session.client, &selection));
        // A broken channel is evicted so the next call reconnects; a healthy
        // session goes back for reuse.
        let keep = !matches!(&outcome, Err(err) if err.code == "io");
        self.controller.ssh_workspace.put(
            project,
            profile_id,
            installation,
            keep.then_some(session),
        );
        outcome.map_err(helper_refusal)
    }

    /// Reuse one project's helper session for a controller Files, Terminal
    /// or Git call: the root is the project's enrolled SSH directory and
    /// `work` receives the typed client plus the opaque root handle.
    pub fn with_ssh_root<T>(
        &self,
        project: &str,
        work: impl FnOnce(&mut HelperClient, &str) -> Result<T, HelperError>,
    ) -> Result<T, (u16, String)> {
        let row = match self.controller.board.project(project) {
            Ok(row) => row,
            Err(BoardError::NotFound(_)) => return Err(not_found("Project not found.")),
            Err(err) => return Err((500, json!({"error": err.to_string()}).to_string())),
        };
        let Some(location) = row.ssh_location else {
            return Err(bad("This project has no SSH location."));
        };
        let directory = location.directory.clone();
        let profile_id = location.profile_id.clone();
        self.ssh_with_session(
            project,
            &profile_id,
            |client| client.select_root(&directory),
            |client, selection| work(client, &selection.root),
        )
    }

    /// POST /api/ssh/provision: the explicit, admin-approved install of the
    /// trusted adjacent helper, stashed persistently once verified.
    pub(super) fn ssh_workspace_provision(&self, call: &routes::Call<'_>) -> (u16, String) {
        let request: ProvisionRequest = match serde_json::from_str(call.body) {
            Ok(request) => request,
            Err(err) => return bad(&err.to_string()),
        };
        if !request.approved {
            return bad("An explicit approval is required to install the helper.");
        }
        if let Err(refusal) = self.ssh_require_project(&request.project) {
            return refusal;
        }
        let store = match self.ssh_store() {
            Ok(store) => store,
            Err(refusal) => return refusal,
        };
        match store.get(&request.project, &request.profile_id) {
            Ok(profile) if profile.pin.is_none() => {
                return (
                    409,
                    json!({"error": "An operator must confirm the SSH host key before provisioning."})
                        .to_string(),
                );
            }
            Ok(_) => {}
            Err(err) if err.starts_with("Profile not found") => {
                return not_found("SSH profile not found.");
            }
            Err(err) => return (500, json!({"error": err}).to_string()),
        }
        // The trusted tree sits next to the controller binary. Provisioning
        // never races a live session: the project lane must be free.
        let lane = self.controller.ssh_workspace.lane(&request.project);
        let _lane = match lane.try_lock() {
            Ok(guard) => guard,
            Err(_) => {
                return (
                    409,
                    json!({"error": "A helper session is in flight for this project; finish it before provisioning."})
                        .to_string(),
                )
            }
        };
        let bin_dir = match std::env::current_exe() {
            Ok(exe) => match exe.parent() {
                Some(dir) => dir.to_path_buf(),
                None => {
                    return (
                        500,
                        json!({"error": "The controller binary has no directory."}).to_string(),
                    )
                }
            },
            Err(err) => return (500, json!({"error": err.to_string()}).to_string()),
        };
        match provision::provision(
            store,
            &request.project,
            &request.profile_id,
            &bin_dir,
            PROVISION_TRANSFER_TIMEOUT,
        ) {
            Ok(installation) => match save_installation(&self.controller.dir, &installation) {
                Ok(()) => ok(json!(installation)),
                Err(err) => (500, json!({"error": err}).to_string()),
            },
            Err(err) => (502, json!({"error": err}).to_string()),
        }
    }

    /// POST /api/ssh/browse: list one remote directory over the helper
    /// protocol. An empty directory starts at the remote home; the reply
    /// names the canonical directory the helper selected.
    pub(super) fn ssh_workspace_browse(&self, call: &routes::Call<'_>) -> (u16, String) {
        let request: BrowseRequest = match serde_json::from_str(call.body) {
            Ok(request) => request,
            Err(err) => return bad(&err.to_string()),
        };
        if let Err(refusal) = self.ssh_require_project(&request.project) {
            return refusal;
        }
        let directory = request.directory.clone();
        if !directory.is_empty() && !canonical_remote_directory(&directory) {
            return bad("The directory must be an absolute canonical remote path.");
        }
        match self.ssh_with_session(
            &request.project,
            &request.profile_id,
            |client| {
                let path = if directory.is_empty() {
                    client.home()?
                } else {
                    directory.clone()
                };
                client.select_root(&path)
            },
            |client, selection| {
                let entries = client.list_files(&selection.root, "")?;
                Ok(json!({
                    "directory": selection.path,
                    "entries": entries,
                    "checkout": selection.checkout,
                }))
            },
        ) {
            Ok(value) => ok(value),
            Err(refusal) => refusal,
        }
    }

    /// POST /api/ssh/location: the guarded project location transition.
    /// Attach and relocate need a profile plus a canonical directory and
    /// verify the remote folder through the helper before the write;
    /// neither field detaches. `expected_directory` is the LOCAL directory
    /// the client last saw (null while the project is on an SSH remote) and
    /// `expected_ssh_location` the SSH location it last saw; both are
    /// re-checked atomically by the board transition. Every transition
    /// keeps the idle guard and never falls back to a local directory.
    pub(super) fn ssh_workspace_location(&self, call: &routes::Call<'_>) -> (u16, String) {
        let request: LocationRequest = match serde_json::from_str(call.body) {
            Ok(request) => request,
            Err(err) => return bad(&err.to_string()),
        };
        if !request.approved {
            return bad("An explicit approval is required to change the location.");
        }
        let row = match self.controller.board.project(&request.project) {
            Ok(row) => row,
            Err(BoardError::NotFound(_)) => return not_found("Project not found."),
            Err(err) => return (500, json!({"error": err.to_string()}).to_string()),
        };
        // The exact state this transition was read against: the local
        // directory and the SSH remote, as the board stores them.
        let expected = LocationExpectation {
            directory: row.directory.clone(),
            ssh_location: row.ssh_location.clone(),
        };
        if request.expected_directory != expected.directory
            || request.expected_ssh_location != expected.ssh_location
        {
            return stale();
        }
        let target = match (request.profile_id.clone(), request.directory.clone()) {
            (Some(profile_id), Some(directory)) => {
                if !canonical_remote_directory(&directory) {
                    return bad("The directory must be an absolute canonical remote path.");
                }
                let store = match self.ssh_store() {
                    Ok(store) => store,
                    Err(refusal) => return refusal,
                };
                match store.get(&request.project, &profile_id) {
                    Ok(profile) if profile.pin.is_none() => {
                        return (
                            409,
                            json!({"error": "An operator must confirm the SSH host key before enrolling this location."})
                                .to_string(),
                        );
                    }
                    Ok(_) => {}
                    Err(err) if err.starts_with("Profile not found") => {
                        return not_found("SSH profile not found.");
                    }
                    Err(err) => return (500, json!({"error": err}).to_string()),
                }
                // Never attach an untrusted or unreachable profile: the
                // selected canonical folder must exist over the helper.
                match self.ssh_with_session(
                    &request.project,
                    &profile_id,
                    |client| client.select_root(&directory),
                    |_, _| Ok(()),
                ) {
                    Ok(()) => {}
                    Err(refusal) => return refusal,
                }
                LocationTarget::Ssh(SshLocation {
                    profile_id,
                    directory,
                })
            }
            (None, None) => LocationTarget::Detach,
            _ => {
                return bad(
                    "Supply a profile and a directory to attach or relocate, or neither to detach.",
                )
            }
        };
        match self
            .controller
            .board
            .transition_ssh_location(&row.id, &expected, target)
        {
            Ok(project) => ok(json!(project)),
            Err(err) => board_refusal(err),
        }
    }
}
