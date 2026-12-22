use super::*;

impl Api {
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
                    .unwrap_or(40);
                let since = query_param_text(path, "since");
                let first_parent = query_param(path, "first_parent").as_deref() != Some("0");
                let branch = query_param_text(path, "branch");
                match crate::git_timeline::timeline(
                    &directory,
                    branch.as_deref(),
                    first_parent,
                    limit,
                    since.as_deref(),
                ) {
                    Ok(timeline) => ok(json!(timeline)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitCommit => {
                let project = query_param(path, "project").unwrap_or_default();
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
                let sha = query_param(path, "sha").unwrap_or_default();
                match crate::git_timeline::commit_diff(&directory, &sha) {
                    Ok((summary, patch)) => ok(json!({"summary": summary, "patch": patch})),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitFileHistory => {
                let project = query_param(path, "project").unwrap_or_default();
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
                match crate::git_timeline::file_history(
                    &directory,
                    &query_param_text(path, "path").unwrap_or_default(),
                    limit,
                ) {
                    Ok(rows) => ok(json!(rows)),
                    Err(err) => bad(&err.to_string()),
                }
            }
            GetGitBranches => {
                let project = query_param(path, "project").unwrap_or_default();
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
                let index = payload["index"].as_u64().unwrap_or(0);
                let outcome = match action {
                    "push" => crate::git_timeline::write::stash_push(
                        &directory,
                        payload["message"]
                            .as_str()
                            .unwrap_or("stashed from Entropy"),
                    ),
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
