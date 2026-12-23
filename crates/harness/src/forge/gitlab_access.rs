//! Resolve GitLab credentials only for a controller-selected project and origin.

use super::{LegacyTokenOp, ProjectPatOp as CredentialOp};
use crate::board::Project;
use crate::controller::Controller;
use crate::forge_instances::ForgeInstances;
use crate::git_projects::enrolled_origin;
use crate::gitlab::{ForgeApiError, GitLab, GitLabEndpoints};
use serde_json::{json, Value};
use url::Url;

const PROVIDER: &str = "gitlab";
const UNCONFIGURED: &str = "GitLab is not configured. Set ENTROPY_GITLAB_API and \
     ENTROPY_GITLAB_WEB on the controller host, or use a project with a GitLab origin.";
const CHANGED: &str = "The GitLab origin changed. Refresh token status and try again.";

/// The canonical form of the legacy GitLab token surface: the origin the
/// host environment reference would be used at, as the WHATWG URL standard
/// serialises it. The same function produces the stored identity and the
/// compared identity, so any endpoint change is a retarget.
fn canonical_surface(web: &str) -> Result<String, String> {
    let url = Url::parse(web).map_err(|_| "GitLab requires a valid endpoint URL.")?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none()
    {
        return Err("GitLab requires a valid http(s) endpoint origin.".into());
    }
    Ok(url.origin().ascii_serialization())
}

/// The legacy GitLab token surface for one project: the canonical host the
/// host environment reference would be used at. Refused for a project whose
/// consumer is a different surface (connected forge settings, or an enrolled
/// origin the host endpoint does not match).
fn legacy_surface(project: &Project, legacy: Option<&GitLabEndpoints>) -> Result<String, String> {
    let legacy = legacy.ok_or(UNCONFIGURED)?;
    if local_legacy_binding(project, legacy) {
        return canonical_surface(&legacy.web);
    }
    let binding = Binding::new(project, Some(legacy))?;
    if binding.enrolled && !binding.matches(legacy) {
        return Err(
            "This project's GitLab origin does not use the legacy token surface; use the \
             project token."
                .to_string(),
        );
    }
    canonical_surface(&legacy.web)
}

fn origin_of(url: &Url) -> Result<String, String> {
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none_or(|host| {
            host == "github.com"
                || !host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
        })
    {
        return Err("GitLab credentials require a valid HTTPS origin.".into());
    }
    Ok(url.origin().ascii_serialization())
}

fn parse_origin(raw: &str) -> Result<String, String> {
    origin_of(&Url::parse(raw).map_err(|_| "GitLab requires a valid HTTPS origin.")?)
}

fn enrolled_web_origin(raw: &str) -> Result<String, String> {
    if raw.starts_with("https://") {
        return parse_origin(raw);
    }
    // An SSH port is not an HTTPS port. SSH enrollment implies the default
    // HTTPS origin for the same host; use an HTTPS remote to select a web port.
    let ssh;
    let raw = if raw.starts_with("ssh://") {
        raw
    } else if let Some((host, path)) = raw
        .strip_prefix("git@")
        .and_then(|value| value.split_once(':'))
    {
        ssh = format!("ssh://git@{host}/{path}");
        &ssh
    } else {
        return Err("GitLab requires an enrolled HTTPS or SSH origin.".into());
    };
    let url = Url::parse(raw).map_err(|_| "GitLab requires a valid enrolled SSH origin.")?;
    let host = url
        .host_str()
        .filter(|_| url.password().is_none() && url.query().is_none() && url.fragment().is_none())
        .ok_or("GitLab requires a valid enrolled SSH origin.")?;
    parse_origin(&format!("https://{host}"))
}

struct Binding {
    origin: String,
    key: String,
    enrolled: bool,
}

impl Binding {
    fn new(project: &Project, legacy: Option<&GitLabEndpoints>) -> Result<Self, String> {
        let instances = ForgeInstances::from_env().map_err(|err| err.to_string())?;
        if super::connected::source_view(project, &instances)?.is_some() {
            return Err("Use the connected forge settings for this project.".into());
        }
        let enrolled = enrolled_origin(project).map_err(|err| err.to_string())?;
        let origin = match enrolled.as_deref() {
            Some(raw) => enrolled_web_origin(raw)?,
            None => parse_origin(&legacy.ok_or(UNCONFIGURED)?.web)?,
        };
        Ok(Self {
            key: format!("{}:{origin}", project.id),
            origin,
            enrolled: enrolled.is_some(),
        })
    }

    fn host(&self) -> &str {
        self.origin.trim_start_matches("https://")
    }

    fn endpoints(&self) -> GitLabEndpoints {
        GitLabEndpoints {
            api: format!("{}/api/v4", self.origin),
            web: self.origin.clone(),
        }
    }

    fn matches(&self, endpoints: &GitLabEndpoints) -> bool {
        [endpoints.api.as_str(), endpoints.web.as_str()]
            .into_iter()
            .all(|url| parse_origin(url).is_ok_and(|origin| origin == self.origin))
    }
}

impl Controller {
    pub(crate) fn gitlab_credential(
        &self,
        project: &str,
        op: CredentialOp<'_>,
    ) -> Result<Value, String> {
        let _locations = self
            .board
            .lock_project_locations()
            .map_err(|err| err.to_string())?;
        let project = self.board.project(project).map_err(|err| err.to_string())?;
        let binding = Binding::new(&project, GitLab::endpoints_from_env().as_ref())?;
        let creds = &self.forge_credentials;
        let check = |origin: &str| {
            if origin == binding.origin {
                Ok(())
            } else {
                Err(CHANGED.to_string())
            }
        };
        let stored = match op {
            CredentialOp::Status => creds.present_bound(PROVIDER, &binding.key),
            CredentialOp::Save { origin, token } => {
                check(origin)?;
                creds.put_bound(PROVIDER, &binding.key, token).map(|_| true)
            }
            CredentialOp::Remove { origin } => {
                check(origin)?;
                creds.clear_bound(PROVIDER, &binding.key).map(|_| false)
            }
        }
        .map_err(|err| err.to_string())?;
        Ok(json!({"origin":binding.origin, "stored":stored}))
    }

    /// Manage the write-only replacement for this project's legacy GitLab
    /// token reference. The binding belongs to the exact legacy host surface
    /// of the project; a stored value replaces the host environment
    /// reference, a tombstone stops it.
    pub(crate) fn gitlab_legacy_token(
        &self,
        project: &str,
        op: LegacyTokenOp<'_>,
    ) -> Result<crate::legacy_secrets::LegacyBindingStatus, String> {
        let _locations = self
            .board
            .lock_project_locations()
            .map_err(|err| err.to_string())?;
        let project = self.board.project(project).map_err(|err| err.to_string())?;
        let surface = legacy_surface(&project, GitLab::endpoints_from_env().as_ref())?;
        let consumer = crate::legacy_secrets::gitlab_consumer(&project.id);
        match op {
            LegacyTokenOp::Status => {
                crate::legacy_secrets::binding_status(&self.secrets, &consumer, &surface)
            }
            LegacyTokenOp::Set { token } => {
                crate::legacy_secrets::set_binding(&self.secrets, &consumer, &surface, token)
            }
            LegacyTokenOp::Rotate { token } => {
                crate::legacy_secrets::rotate_binding(&self.secrets, &consumer, &surface, token)
            }
            LegacyTokenOp::Remove => {
                crate::legacy_secrets::remove_binding(&self.secrets, &consumer)
            }
        }
    }

    pub(crate) fn gitlab_client(
        &self,
        project: &str,
        expected_host: Option<&str>,
    ) -> Result<GitLab, String> {
        let legacy = GitLab::endpoints_from_env();
        let project = self.board.project(project).map_err(|err| err.to_string())?;
        let settings = self.forge.settings(&project.id)?;
        let local = legacy
            .as_ref()
            .filter(|legacy| expected_host.is_none() && local_legacy_binding(&project, legacy));
        if let Some(legacy) = local {
            // A stored binding replaces the host environment reference for
            // this exact project surface; a tombstone stops the consumer.
            let surface = canonical_surface(&legacy.web)?;
            return match crate::legacy_secrets::resolve(
                &self.secrets,
                &crate::legacy_secrets::gitlab_consumer(&project.id),
                &surface,
            )? {
                Some(token) => {
                    GitLab::from_env_with(&token, legacy.clone()).map_err(|err| err.to_string())
                }
                None => legacy_client(legacy, settings.token_var.as_deref()),
            };
        }
        let binding = match Binding::new(&project, legacy.as_ref()) {
            Ok(binding) => binding,
            Err(error) => {
                // An inherited origin can retain legacy CLI reads but cannot
                // select a PAT. A saved link alone does not authorize its host.
                if let Some(host) = expected_host.filter(|host| {
                    let raw_alias = match enrolled_origin(&project) {
                        Err(crate::git_projects::EnrolledOriginError::Unavailable) => true,
                        Ok(Some(raw)) if project.git_url.is_none() => {
                            raw.split_once(':').is_some_and(|(name, path)| {
                                super::safe_part(name) && !path.starts_with("//")
                            })
                        }
                        _ => false,
                    };
                    raw_alias
                        && super::Item::origin(&project).is_some_and(|item| {
                            item.forge == super::ForgeKind::GitLab
                                && item.host.eq_ignore_ascii_case(host)
                        })
                }) {
                    return GitLab::from_glab(host).map_err(|err| err.to_string());
                }
                return Err(error);
            }
        };
        if expected_host.is_some_and(|host| !host.eq_ignore_ascii_case(binding.host())) {
            return Err("The GitLab item is not on this project's GitLab origin.".into());
        }
        let origin_matches = legacy
            .as_ref()
            .is_some_and(|legacy| binding.matches(legacy));
        let token = self
            .forge_credentials
            .resolve_bound(PROVIDER, &binding.key)
            .map_err(|err| err.to_string())?;
        if let Some(token) = token {
            let endpoints = legacy
                .filter(|_| origin_matches)
                .unwrap_or_else(|| binding.endpoints());
            return GitLab::from_stored_pat(&token, endpoints).map_err(|err| err.to_string());
        }

        // Host tokens and endpoint overrides belong to the configured GitLab.
        // Never send them to another enrolled origin. A project without a
        // remote reaches this point only with configured endpoints.
        if let Some(legacy) = legacy.filter(|_| !binding.enrolled || origin_matches) {
            // A stored binding replaces the host environment reference for
            // this exact project surface; a tombstone stops the consumer.
            let surface = canonical_surface(&legacy.web)?;
            if let Some(token) = crate::legacy_secrets::resolve(
                &self.secrets,
                &crate::legacy_secrets::gitlab_consumer(&project.id),
                &surface,
            )? {
                let client =
                    GitLab::from_env_with(&token, legacy).map_err(|err| err.to_string())?;
                return Ok(if binding.enrolled {
                    client.bind_link_origin(binding.origin)
                } else {
                    client
                });
            }
            let var = token_variable(settings.token_var.as_deref())?;
            match GitLab::from_env(var, legacy) {
                Ok(client) => {
                    return Ok(if binding.enrolled {
                        client.bind_link_origin(binding.origin)
                    } else {
                        client
                    });
                }
                Err(ForgeApiError::NoToken(_)) if settings.token_var.is_none() => {}
                Err(err) => return Err(err.to_string()),
            }
        }
        GitLab::from_glab(binding.host()).map_err(|err| err.to_string())
    }

    pub(crate) fn gitlab_verify_legacy(
        &self,
        project: &str,
        variable: &str,
    ) -> Result<crate::gitlab::GitLabIdentity, String> {
        let project = self.board.project(project).map_err(|err| err.to_string())?;
        let legacy = GitLab::endpoints_from_env();
        let legacy = legacy.ok_or(UNCONFIGURED)?;
        if !local_legacy_binding(&project, &legacy) {
            let binding = Binding::new(&project, Some(&legacy))?;
            if binding.enrolled && !binding.matches(&legacy) {
                return Err(
                    "The legacy token endpoints do not match this project's GitLab origin.".into(),
                );
            }
        }
        legacy_client(&legacy, Some(variable))?
            .whoami()
            .map_err(|err| err.to_string())
    }
}

fn legacy_client(endpoints: &GitLabEndpoints, variable: Option<&str>) -> Result<GitLab, String> {
    GitLab::from_env(token_variable(variable)?, endpoints.clone()).map_err(|err| err.to_string())
}

/// A name saved before the rule existed is refused when it would be read.
fn token_variable(saved: Option<&str>) -> Result<&str, String> {
    match saved {
        Some(name) if !crate::forge_store::gitlab_token_var(name) => {
            Err(crate::forge_store::TOKEN_VAR_RULE.into())
        }
        Some(name) => Ok(name),
        None => Ok("GITLAB_TOKEN"),
    }
}

// The historical HTTP override is accepted only for a local legacy service
// with no enrolled remote. It cannot select the origin of a stored PAT.
fn local_legacy_binding(project: &Project, endpoints: &GitLabEndpoints) -> bool {
    let loopback = |raw: &str| {
        Url::parse(raw).ok().is_some_and(|url| {
            url.scheme() == "http"
                && url.username().is_empty()
                && url.password().is_none()
                && url
                    .host_str()
                    .and_then(|host| {
                        host.trim_matches(['[', ']'])
                            .parse::<std::net::IpAddr>()
                            .ok()
                    })
                    .is_some_and(|ip| ip.is_loopback())
        })
    };
    matches!(enrolled_origin(project), Ok(None))
        && loopback(&endpoints.web)
        && loopback(&endpoints.api)
}

#[cfg(test)]
mod tests {
    use crate::controller::Controller;

    #[test]
    fn an_ambient_token_gets_no_client_without_configured_endpoints() {
        assert!(std::env::var_os("ENTROPY_GITLAB_API").is_none());
        assert!(std::env::var_os("ENTROPY_GITLAB_WEB").is_none());
        let dir = Controller::scratch("gitlab-unconfigured");
        let controller = Controller::open_fixture(&dir, 1).unwrap();
        let project = controller.board.create_project("No remote").unwrap().id;
        std::env::set_var("GITLAB_TOKEN", "fixture-ambient-token");
        // Building a client sends no request.
        let built = controller.gitlab_client(&project, None).is_ok();
        std::env::remove_var("GITLAB_TOKEN");
        assert!(!built);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
