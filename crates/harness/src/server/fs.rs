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
            GetFsRead => {
                let project_id = query_param(path, "project").unwrap_or_default();
                let rel = query_param_text(path, "path").unwrap_or_default();
                if self.controller.on_phone() && !crate::policy::canonical_path(&rel) {
                    return bad("Expected a path in the phone workspace.");
                }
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
                            Ok((text, truncated)) => {
                                ok(json!({"path": rel, "text": text, "truncated": truncated}))
                            }
                            Err(err) => bad(&err.to_string()),
                        }
                    }
                    Ok(None) => bad("project has no enrolled directory"),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostFsAccess => {
                // The probe answers truthfully only for a signed-in admin or
                // a direct loopback transport. Everyone else gets false: the
                // answer never discloses that the project exists.
                let value = parse_json(call.body);
                let project = value["project"].as_str().unwrap_or("");
                let signed_in_admin = call.token.is_some_and(|token| {
                    self.controller
                        .auth
                        .session(token)
                        .ok()
                        .flatten()
                        .is_some_and(|principal| principal.role >= crate::auth::Role::Admin)
                });
                let loopback = call
                    .transport
                    .is_some_and(|transport| transport.loopback && transport.direct_authority);
                if project.is_empty() || (!self.auth_required() && !signed_in_admin && !loopback) {
                    return ok(json!({"edit": false, "terminal": false}));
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
