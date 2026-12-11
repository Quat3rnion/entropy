use super::*;

impl Api {
    pub(super) fn handle_fs(
        &self,
        operation: crate::server::routes::Fs,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Fs::*;
        let routes::Call { path, .. } = *call;
        match operation {
            GetFsRoots => ok(json!(self.controller.explorer.roots())),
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
        }
    }
}
