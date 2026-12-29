use super::*;
use crate::remote_helper::HelperError;

/// Map a serialization failure to the stable internal helper error.
fn internal(err: serde_json::Error) -> HelperError {
    HelperError::new("internal", err.to_string())
}

impl Api {
    /// True when the project's checkout lives on an SSH host, so its Git
    /// page is served through the helper session instead of a local path.
    fn git_is_ssh(&self, project: &str) -> bool {
        matches!(
            &self.controller.board.project(project),
            Ok(row) if row.ssh_location.is_some()
        )
    }

    fn git_remote_overview(&self, project: &str, limit: u64) -> (u16, String) {
        self.with_ssh_root(project, |client, root| {
            let timeline = client.git_log(root, None, false, limit, None)?;
            let mut branches = client.git_branches(root)?;
            branches.retain(|branch| !branch.name.contains('/'));
            let stashes = client.git_stashes(root)?;
            let status = client.git_status(root)?;
            let mut map = serde_json::Map::new();
            map.insert(
                "timeline".to_string(),
                serde_json::to_value(&timeline).map_err(internal)?,
            );
            map.insert(
                "branches".to_string(),
                serde_json::to_value(&branches).map_err(internal)?,
            );
            map.insert(
                "stashes".to_string(),
                serde_json::to_value(&stashes).map_err(internal)?,
            );
            map.insert(
                "status".to_string(),
                serde_json::to_value(&status).map_err(internal)?,
            );
            Ok(Value::Object(map))
        })
        .map_or_else(|refusal| refusal, |value| ok(value))
    }

    #[allow(clippy::too_many_arguments)]
    fn git_remote_timeline(
        &self,
        project: &str,
        limit: u64,
        since: Option<String>,
        first_parent: bool,
        branch: Option<String>,
    ) -> (u16, String) {
        self.with_ssh_root(project, |client, root| {
            let timeline = client.git_log(
                root,
                branch.as_deref(),
                first_parent,
                limit,
                since.as_deref(),
            )?;
            serde_json::to_value(timeline).map_err(internal)
        })
        .map_or_else(|refusal| refusal, |value| ok(value))
    }

    fn git_remote_commit(&self, project: &str, sha: &str) -> (u16, String) {
        self.with_ssh_root(project, |client, root| {
            let diff = client.git_commit_diff(root, sha)?;
            Ok(json!({
                "summary": {
                    "sha": diff.sha,
                    "files": diff.files,
                    "truncated": diff.truncated,
                },
                "patch": diff.patch,
            }))
        })
        .map_or_else(|refusal| refusal, |value| ok(value))
    }

    fn git_remote_file_history(&self, project: &str, path: &str, limit: u64) -> (u16, String) {
        self.with_ssh_root(project, |client, root| {
            let rows = client.git_file_history(root, path, limit)?;
            serde_json::to_value(rows).map_err(internal)
        })
        .map_or_else(|refusal| refusal, |value| ok(value))
    }

    fn git_remote_branches(&self, project: &str) -> (u16, String) {
        self.with_ssh_root(project, |client, root| {
            let rows = client.git_branches(root)?;
            serde_json::to_value(rows).map_err(internal)
        })
        .map_or_else(|refusal| refusal, |value| ok(value))
    }

    fn git_remote_stashes(&self, project: &str) -> (u16, String) {
        self.with_ssh_root(project, |client, root| {
            let rows = client.git_stashes(root)?;
            serde_json::to_value(rows).map_err(internal)
        })
        .map_or_else(|refusal| refusal, |value| ok(value))
    }

    fn git_remote_branch_write(&self, project: &str, action: &str, name: &str) -> (u16, String) {
        self.with_ssh_root(project, |client, root| {
            match action {
                "create" => client.git_create_branch(root, name),
                "checkout_new" => client.git_checkout_new_branch(root, name),
                "checkout" => client.git_checkout_branch(root, name),
                "delete" => client.git_delete_branch(root, name),
                _ => {
                    return Err(HelperError::new(
                        "invalid_request",
                        "action must be create, checkout_new, checkout or delete",
                    ));
                }
            }?;
            Ok(json!({"action": action, "branch": name, "done": true}))
        })
        .map_or_else(|refusal| refusal, |value| ok(value))
    }

    fn git_remote_stash_write(
        &self,
        project: &str,
        action: &str,
        index: u64,
        message: &str,
    ) -> (u16, String) {
        self.with_ssh_root(project, |client, root| {
            match action {
                "push" => client.git_stash_push(root, message),
                "apply" => client.git_stash_apply(root, index),
                "pop" => client.git_stash_pop(root, index),
                "drop" => client.git_stash_drop(root, index),
                _ => {
                    return Err(HelperError::new(
                        "invalid_request",
                        "action must be push, apply, pop or drop",
                    ));
                }
            }?;
            Ok(json!({"action": action, "index": index, "done": true}))
        })
        .map_or_else(|refusal| refusal, |value| ok(value))
    }

    pub(super) fn handle_git(
        &self,
        operation: crate::server::routes::Git,
        call: &crate::server::routes::Call<'_>,
    ) -> (u16, String) {
        use crate::server::routes::Git::*;
        let routes::Call { path, body, .. } = *call;
        match operation {
            GetGitOverview => {
                let project = query_param(path, "project").unwrap_or_default();
                if self.git_is_ssh(&project) {
                    let limit = query_param(path, "limit")
                        .and_then(|value| value.parse().ok())
                        .unwrap_or(30);
                    return self.git_remote_overview(&project, limit);
                }
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(30);
                match crate::git_timeline::overview(&directory, false, limit) {
                    Ok(map) => ok(json!(map)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitTimeline => {
                let project = query_param(path, "project").unwrap_or_default();
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(40);
                let since = query_param_text(path, "since");
                let first_parent = query_param(path, "first_parent").as_deref() != Some("0");
                let branch = query_param_text(path, "branch");
                if self.git_is_ssh(&project) {
                    return self.git_remote_timeline(&project, limit, since, first_parent, branch);
                }
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                match crate::git_timeline::timeline(
                    &directory,
                    branch.as_deref(),
                    first_parent,
                    limit as usize,
                    since.as_deref(),
                ) {
                    Ok(timeline) => ok(json!(timeline)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitCommit => {
                let project = query_param(path, "project").unwrap_or_default();
                let sha = query_param(path, "sha").unwrap_or_default();
                if self.git_is_ssh(&project) {
                    return self.git_remote_commit(&project, &sha);
                }
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                match crate::git_timeline::commit_diff(&directory, &sha) {
                    Ok((summary, patch)) => ok(json!({"summary": summary, "patch": patch})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitFileHistory => {
                let project = query_param(path, "project").unwrap_or_default();
                let limit = query_param(path, "limit")
                    .and_then(|value| value.parse().ok())
                    .unwrap_or(30);
                let path_arg = query_param_text(path, "path").unwrap_or_default();
                if self.git_is_ssh(&project) {
                    return self.git_remote_file_history(&project, &path_arg, limit);
                }
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                match crate::git_timeline::file_history(&directory, &path_arg, limit as usize) {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitBranches => {
                let project = query_param(path, "project").unwrap_or_default();
                if self.git_is_ssh(&project) {
                    return self.git_remote_branches(&project);
                }
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                match crate::git_timeline::branches(&directory) {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitStashes => {
                let project = query_param(path, "project").unwrap_or_default();
                if self.git_is_ssh(&project) {
                    return self.git_remote_stashes(&project);
                }
                let directory = match self.controller.board.project(&project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                match crate::git_timeline::stashes(&directory) {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostGitBranches => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let action = payload["action"].as_str().unwrap_or("");
                let name = payload["name"].as_str().unwrap_or("");
                let project = payload["project_id"].as_str().unwrap_or("");
                if self.git_is_ssh(project) {
                    return self.git_remote_branch_write(project, action, name);
                }
                let directory = match self.controller.board.project(project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                let outcome = match action {
                    "create" => crate::git_timeline::write::create_branch(&directory, name),
                    "checkout_new" => {
                        crate::git_timeline::write::checkout_new_branch(&directory, name)
                    }
                    "checkout" => crate::git_timeline::write::checkout(&directory, name),
                    "delete" => crate::git_timeline::write::delete_branch(&directory, name),
                    _ => Err(crate::git_timeline::GitViewError::Invalid(
                        "action must be create, checkout_new, checkout or delete".into(),
                    )),
                };
                match outcome {
                    Ok(()) => ok(json!({"action": action, "branch": name, "done": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            PostGitStashes => {
                let payload: Value = serde_json::from_str(body).unwrap_or(json!({}));
                let action = payload["action"].as_str().unwrap_or("");
                let project = payload["project_id"].as_str().unwrap_or("");
                let index = payload["index"].as_u64().unwrap_or(0);
                let message = payload["message"]
                    .as_str()
                    .unwrap_or("stashed from Entropy");
                if self.git_is_ssh(project) {
                    return self.git_remote_stash_write(project, action, index, message);
                }
                let directory = match self.controller.board.project(project) {
                    Ok(project) => project
                        .directory
                        .map(std::path::PathBuf::from)
                        .filter(|path| path.is_dir()),
                    _ => None,
                };
                let Some(directory) = directory else {
                    return bad("the project has no enrolled directory");
                };
                let outcome = match action {
                    "push" => crate::git_timeline::write::stash_push(&directory, message),
                    "apply" => crate::git_timeline::write::stash_apply(&directory, index),
                    "pop" => crate::git_timeline::write::stash_pop(&directory, index),
                    "drop" => crate::git_timeline::write::stash_drop(&directory, index),
                    _ => Err(crate::git_timeline::GitViewError::Invalid(
                        "action must be push, apply, pop or drop".into(),
                    )),
                };
                match outcome {
                    Ok(()) => ok(json!({"action": action, "index": index, "done": true})),
                    Err(err) => bad(&err.to_string()),
                }
            }
        }
    }
}
