//! Controller-only credentials for projects enrolled on hosted GitHub.

use super::{github_client::GitHub, safe_part, ForgeError, Item, ProjectPatOp as CredentialOp};
use crate::board::Project;
use crate::controller::Controller;
use crate::forge_instances::ForgeInstances;
use crate::git_projects::enrolled_origin;
use serde_json::{json, Value};
use url::Url;

const HOST: &str = "github.com";
const ORIGIN: &str = "https://github.com";
const PROVIDER: &str = "github";
const NO_ORIGIN: &str = "Enroll the project with an exact github.com repository origin first.";

fn repository(project: &Project) -> Result<Option<String>, String> {
    let raw = enrolled_origin(project).map_err(|err| err.to_string())?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let instances = ForgeInstances::from_env().map_err(|err| err.to_string())?;
    if super::connected::source_view(project, &instances)?.is_some() {
        return Ok(None);
    }
    let ssh;
    let url = if let Some(path) = raw.strip_prefix("git@github.com:") {
        ssh = format!("ssh://git@github.com/{path}");
        ssh.as_str()
    } else {
        raw.as_ref()
    };
    let Some(parsed) = Url::parse(url).ok().filter(|url| {
        url.host_str() == Some(HOST)
            && url.password().is_none()
            && url.port().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && ((url.scheme() == "https" && url.username().is_empty())
                || (url.scheme() == "ssh" && url.username() == "git"))
    }) else {
        return Ok(None);
    };
    // Do not let URL normalization authorize a malformed raw repo path.
    let path = url.split_once("://").and_then(|(_, rest)| {
        rest.split_once('/')
            .map(|(_, path)| path.trim_end_matches('/'))
    });
    let Some(path) = path.filter(|path| *path == parsed.path().trim_matches('/')) else {
        return Ok(None);
    };
    let repo = path.strip_suffix(".git").unwrap_or(path);
    Ok(
        (repo.split('/').count() == 2 && repo.split('/').all(safe_part))
            .then(|| repo.to_ascii_lowercase()),
    )
}

fn key(project: &Project) -> String {
    format!("{}:{ORIGIN}", project.id)
}

impl Controller {
    pub(crate) fn github_credential(
        &self,
        id: &str,
        op: CredentialOp<'_>,
    ) -> Result<Value, String> {
        let _locations = self
            .board
            .lock_project_locations()
            .map_err(|err| err.to_string())?;
        let project = self.board.project(id).map_err(|err| err.to_string())?;
        repository(&project)?.ok_or(NO_ORIGIN)?;
        let key = key(&project);
        let check = |origin| {
            if origin == ORIGIN {
                Ok(())
            } else {
                Err("The GitHub origin changed. Refresh token status and try again.".to_string())
            }
        };
        let creds = &self.forge_credentials;
        let stored = match op {
            CredentialOp::Status => creds.present_bound(PROVIDER, &key),
            CredentialOp::Save { origin, token } => {
                check(origin)?;
                creds.put_bound(PROVIDER, &key, token).map(|_| true)
            }
            CredentialOp::Remove { origin } => {
                check(origin)?;
                creds.clear_bound(PROVIDER, &key).map(|_| false)
            }
        }
        .map_err(|err| err.to_string())?;
        Ok(json!({"origin":ORIGIN, "stored":stored}))
    }

    pub(crate) fn github_client(
        &self,
        project: &Project,
        item: &Item,
    ) -> Result<GitHub, ForgeError> {
        // Existing gh reads can use legacy local Git routes. Those routes
        // cannot select a PAT unless they agree with the exact enrollment.
        if item.host != HOST
            || !repository(project)
                .ok()
                .flatten()
                .is_some_and(|repo| repo.eq_ignore_ascii_case(&item.repo))
        {
            return Ok(GitHub::host_cli());
        }
        match self
            .forge_credentials
            .resolve_bound(PROVIDER, &key(project))
            .map_err(|err| ForgeError::Read(err.to_string()))?
        {
            Some(token) => GitHub::stored_pat(&token),
            None => Ok(GitHub::host_cli()),
        }
    }

    pub(crate) fn github_account(&self, id: &str) -> Result<Value, String> {
        let project = self.board.project(id).map_err(|err| err.to_string())?;
        let item = Item::github(&project, crate::forge_store::ForgeLinkKind::Issue, 0)?;
        let value = self
            .github_client(&project, &item)
            .and_then(|client| client.feed_api("user"))
            .map_err(|err| err.to_string())?;
        let username = value["login"]
            .as_str()
            .filter(|name| !name.is_empty() && name.len() <= 128)
            .ok_or("GitHub did not return an account name.")?;
        Ok(json!({"username":username}))
    }
}
