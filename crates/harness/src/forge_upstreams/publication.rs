use super::*;
use crate::forge::{Destination, Target};
use serde::Serialize;
use std::path::Path;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Action {
    Branch,
    DraftPr,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub upstream_id: String,
    pub repository_key: String,
    pub candidate_revision: String,
    pub action: Action,
}

#[derive(Clone, Debug, Deserialize, Serialize, Eq, PartialEq)]
pub(crate) struct Approved {
    pub selection: Selection,
    pub remote_name: String,
}

impl Controller {
    pub(crate) fn publication_token(
        &self,
        project: &str,
        selection: &Selection,
    ) -> Result<String, String> {
        let row = self
            .secondary(project, &selection.upstream_id)
            .map_err(|e| e.to_string())?;
        let key = row.key().map_err(|e| e.to_string())?;
        if key != selection.repository_key {
            return Err("Secondary identity changed.".into());
        }
        self.forge_credentials
            .resolve_bound(&row.platform, &credential_binding(project, &key))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "Store a token for this secondary upstream first.".into())
    }
    pub(crate) fn resolve_publication_target(
        &self,
        project: &Project,
        selection: &Selection,
    ) -> Result<(Approved, Destination), String> {
        let settings = self
            .board
            .project_settings(&project.id)
            .map_err(|e| e.to_string())?;
        if self.on_phone() || settings.network_forbidden() {
            return Err("Secondary publication is not permitted here.".into());
        }
        let row = self
            .secondary(&project.id, &selection.upstream_id)
            .map_err(|e| e.to_string())?;
        if row.key().map_err(|e| e.to_string())? != selection.repository_key
            || primary_identity(project).is_some_and(|(p, h, r)| {
                p.as_str() == row.platform && h == row.host && r == row.repository
            })
        {
            return Err("Secondary upstream identity changed.".into());
        }
        let root = Path::new(
            project
                .directory
                .as_deref()
                .ok_or("Missing enrolled checkout.")?,
        );
        let remote_name = row.verified_remote(root)?;
        // The secondary's base is its own default branch, resolved from the
        // forge. The enrolled checkout branch belongs to the primary forge and
        // must not be reused. A branch-only publication pushes a ref and has
        // no base to bind.
        let base = match selection.action {
            Action::DraftPr => {
                let base = self.secondary_default_branch(&row)?;
                crate::verifier::git(root, &["check-ref-format", &format!("refs/heads/{base}")])?;
                base
            }
            Action::Branch => String::new(),
        };
        Ok((
            Approved {
                selection: selection.clone(),
                remote_name,
            },
            Destination {
                host: row.host,
                target: Target::new(row.repository, base),
                kind: if row.platform == "github" {
                    ForgeKind::GitHub
                } else {
                    ForgeKind::GitLab
                },
            },
        ))
    }
}
