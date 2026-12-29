use super::*;

/// Whole-file editing cap. The request-body limit for a save leaves room for
/// JSON escaping around this payload.
const MAX_EDIT_BYTES: usize = 4 * 1024 * 1024;

impl Api {
    /// The enrolled directory of a project, when it has one.
    pub(super) fn enrolled_root(
        &self,
        project: &str,
    ) -> Result<Option<std::path::PathBuf>, String> {
        self.controller
            .board
            .project(project)
            .map_err(|err| err.to_string())
            .and_then(|project| self.controller.workspace_root(&project))
    }

    /// The remote checkout location of a project, when it is enrolled on an
    /// SSH host. An SSH project holds no local directory and never falls
    /// back to one.
    pub(super) fn ssh_location(
        &self,
        project: &str,
    ) -> Result<Option<crate::board::SshLocation>, String> {
        self.controller
            .board
            .project(project)
            .map_err(|err| err.to_string())
            .map(|project| project.ssh_location)
    }

    /// The role of a real signed-in caller, when the presented token
    /// resolves to a session. A launch proof or a native credential never
    /// resolves here, so an SSH branch can tell a signed-in admin from a
    /// loopback caller.
    pub(super) fn signed_in_role(
        &self,
        call: &crate::server::routes::Call<'_>,
    ) -> Option<crate::auth::Role> {
        call.token
            .and_then(|token| self.controller.auth.session(token).ok().flatten())
            .map(|principal| principal.role)
    }

    /// The SSH guard for original editing and PTY access: a real signed-in
    /// Admin or Owner session. The loopback proof never stands in for it.
    pub(super) fn require_ssh_admin(
        &self,
        call: &crate::server::routes::Call<'_>,
    ) -> Result<(), (u16, String)> {
        if self
            .signed_in_role(call)
            .is_some_and(|role| role >= crate::auth::Role::Admin)
        {
            Ok(())
        } else {
            Err((
                403,
                json!({"error":"SSH editing and terminals need a signed-in admin."}).to_string(),
            ))
        }
    }

    pub(super) fn handle_fs(
        &self,
        operation: crate::server::routes::Fs,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Fs::*;
        let routes::Call { path, .. } = *call;
        match operation {
            GetFsRoots => ok(json!(self.controller.explorer.roots())),
            // Picker roots for dedicated project creation and import, each
            // with a read-only verdict. The preflight never writes.
            GetFsProjectRoots => ok(json!(self.controller.project_root_statuses())),
            GetFsBrowse => {
                let path = query_param_text(path, "path").unwrap_or_default();
                match self.controller.explorer.browse(&path) {
                    Ok(entries) => ok(json!(entries)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetFsEnrollment => {
                let path = query_param_text(path, "path").unwrap_or_default();
                match self.controller.folder_enrollment(&path) {
                    Ok(enrollment) => ok(json!(enrollment)),
                    Err(err) => bad(&err),
                }
            }
            GetFsProject => {
                let project_id = query_param(path, "project").unwrap_or_default();
                let rel = query_param_text(path, "path").unwrap_or_default();
                if self.controller.on_phone()
                    && !rel.is_empty()
                    && !crate::policy::canonical_path(&rel)
                {
                    return bad("Expected a path in the phone workspace.");
                }
                match self.ssh_location(&project_id) {
                    // An SSH project lists its remote checkout through the
                    // guarded workspace session; there is no local fallback.
                    Ok(Some(_location)) => match self
                        .with_ssh_root(&project_id, |client, root| client.list_files(root, &rel))
                    {
                        Ok(entries) => ok(json!(entries)),
                        Err((status, body)) => (status, body),
                    },
                    Ok(None) | Err(_) => {
                        let root = self
                            .controller
                            .board
                            .project(&project_id)
                            .map_err(|err| err.to_string())
                            .and_then(|project| self.controller.workspace_root(&project));
                        match root {
                            Ok(Some(directory)) => {
                                match self.controller.explorer.list_project(&directory, &rel) {
                                    Ok(entries) => ok(json!(entries)),
                                    Err(err) => bad(&err.to_string()),
                                }
                            }
                            Ok(None) => bad("project has no enrolled directory"),
                            Err(err) => bad(&err.to_string()),
                        }
                    }
                }
            }
            GetFsRead => {
                let project_id = query_param(path, "project").unwrap_or_default();
                let rel = query_param_text(path, "path").unwrap_or_default();
                if self.controller.on_phone() && !crate::policy::canonical_path(&rel) {
                    return bad("Expected a path in the phone workspace.");
                }
                match self.ssh_location(&project_id) {
                    // The remote preview is redacted and bounded by the
                    // helper, exactly like the local read_project preview.
                    Ok(Some(_location)) => match self
                        .with_ssh_root(&project_id, |client, root| client.preview_file(root, &rel))
                    {
                        Ok(preview) => ok(json!({
                            "path": rel,
                            "text": preview.text,
                            "truncated": preview.truncated,
                        })),
                        Err((status, body)) => (status, body),
                    },
                    Ok(None) | Err(_) => {
                        let root = self
                            .controller
                            .board
                            .project(&project_id)
                            .map_err(|err| err.to_string())
                            .and_then(|project| self.controller.workspace_root(&project));
                        match root {
                            Ok(Some(directory)) => {
                                match self
                                    .controller
                                    .explorer
                                    .read_project(&directory, &rel, 65_536)
                                {
                                    Ok((text, truncated)) => ok(
                                        json!({"path": rel, "text": text, "truncated": truncated}),
                                    ),
                                    Err(err) => bad(&err.to_string()),
                                }
                            }
                            Ok(None) => bad("project has no enrolled directory"),
                            Err(err) => bad(&err.to_string()),
                        }
                    }
                }
            }
            PostFsAccess => {
                // The probe answers truthfully only for a signed-in admin or
                // a direct loopback transport. Everyone else gets false: the
                // answer never discloses that the project exists.
                let value = parse_json(call.body);
                let project = value["project"].as_str().unwrap_or("");
                let signed_in_admin = self
                    .signed_in_role(call)
                    .is_some_and(|role| role >= crate::auth::Role::Admin);
                let loopback = call
                    .transport
                    .is_some_and(|transport| transport.loopback && transport.direct_authority);
                if project.is_empty() || (!self.auth_required() && !signed_in_admin && !loopback) {
                    return ok(json!({"edit": false, "terminal": false}));
                }
                if let Ok(Some(location)) = self.ssh_location(project) {
                    // An SSH project's availability is its confirmed profile:
                    // the helper is Linux-only and the remote shell needs no
                    // local PTY, so a probe that can edit can also run one.
                    let edit = self
                        .ssh_store()
                        .ok()
                        .and_then(|store| store.get(project, &location.profile_id).ok())
                        .is_some_and(|profile| profile.pin.is_some());
                    return ok(json!({"edit": edit, "terminal": edit}));
                }
                let edit = self
                    .enrolled_root(project)
                    .ok()
                    .flatten()
                    .is_some_and(|root| root.is_dir());
                let terminal = edit && cfg!(unix);
                ok(json!({"edit": edit, "terminal": terminal}))
            }
            PostFsEdit => {
                let value = parse_json(call.body);
                let (Some(project), Some(rel)) = (
                    value["project"].as_str().filter(|p| !p.is_empty()),
                    value["path"].as_str(),
                ) else {
                    return bad("Supply a project and a path.");
                };
                if let Ok(Some(_location)) = self.ssh_location(project) {
                    // Original editing over SSH is guarded by a real
                    // signed-in Admin or Owner session, never the proof.
                    if let Err(refusal) = self.require_ssh_admin(call) {
                        return refusal;
                    }
                    return match self
                        .with_ssh_root(project, |client, root| client.read_file(root, rel))
                    {
                        Ok(read) => ok(json!({"text": read.text, "version": read.version})),
                        Err((status, body)) => (status, body),
                    };
                }
                match self.enrolled_root(project) {
                    Err(err) => bad(&err),
                    Ok(None) => not_found("project has no enrolled directory"),
                    Ok(Some(root)) => {
                        match self
                            .controller
                            .explorer
                            .read_editable(&root, rel, MAX_EDIT_BYTES)
                        {
                            Err(crate::fs::FsError::NotFound(_)) => not_found(rel),
                            Err(err) => bad(&err.to_string()),
                            Ok(bytes) => {
                                if bytes.contains(&0) {
                                    return bad("The file is binary.");
                                }
                                match String::from_utf8(bytes.clone()) {
                                    Err(_) => bad("The file is not valid UTF-8."),
                                    Ok(text) => ok(json!({
                                        "text": text,
                                        "version": crate::types::revision_of(&bytes),
                                    })),
                                }
                            }
                        }
                    }
                }
            }
            PostFsSave => {
                let value = parse_json(call.body);
                let (Some(project), Some(rel), Some(version), Some(text)) = (
                    value["project"].as_str().filter(|p| !p.is_empty()),
                    value["path"].as_str(),
                    value["version"].as_str(),
                    value["text"].as_str(),
                ) else {
                    return bad("Supply a project, path, version and text.");
                };
                if text.len() > MAX_EDIT_BYTES {
                    return bad("The file is too large to edit.");
                }
                if text.contains('\0') {
                    return bad("Text cannot contain NUL characters.");
                }
                if let Ok(Some(_location)) = self.ssh_location(project) {
                    // Original saving over SSH is guarded by a real signed-in
                    // Admin or Owner session. The helper re-checks the version
                    // atomically, so a stale version still conflicts; a
                    // transport failure is never replayed, the caller must
                    // reconnect and retry explicitly.
                    if let Err(refusal) = self.require_ssh_admin(call) {
                        return refusal;
                    }
                    return match self.with_ssh_root(project, |client, root| {
                        client.save_file(root, rel, version, text)
                    }) {
                        Ok(saved) => ok(json!({"version": saved.version})),
                        Err((status, body)) => (status, body),
                    };
                }
                match self.enrolled_root(project) {
                    Err(err) => bad(&err),
                    Ok(None) => not_found("project has no enrolled directory"),
                    Ok(Some(root)) => {
                        match self
                            .controller
                            .explorer
                            .read_editable(&root, rel, MAX_EDIT_BYTES)
                        {
                            Err(crate::fs::FsError::NotFound(_)) => not_found(rel),
                            Err(err) => bad(&err.to_string()),
                            Ok(current) => {
                                if crate::types::revision_of(&current) != version {
                                    return (
                                        409,
                                        json!({"error":"The file changed since it was read; reload before saving."}).to_string(),
                                    );
                                }
                                match self.controller.explorer.write_editable(
                                    &root,
                                    rel,
                                    text.as_bytes(),
                                    Some(version),
                                ) {
                                    Err(crate::fs::FsError::NotFound(_)) => not_found(rel),
                                    Err(crate::fs::FsError::Conflict(_)) => (
                                        409,
                                        json!({"error":"The file changed since it was read; reload before saving."}).to_string(),
                                    ),
                                    Err(err) => bad(&err.to_string()),
                                    Ok(()) => ok(json!({
                                        "version": crate::types::revision_of(text.as_bytes()),
                                    })),
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
