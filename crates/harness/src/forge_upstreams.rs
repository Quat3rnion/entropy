//! Operator-managed secondary forge upstreams.
//!
//! A project keeps one PRIMARY forge: the derived enrolled-origin path, which
//! is never stored. Secondaries are stored records scoped to one project,
//! identified by (platform, canonical host, repository). The `/forge/source`
//! response keeps its `{github, connected}` keys byte-identical and adds
//! `secondaries` listing them. The registry supports GitHub and GitLab; it
//! exposes credentials only through project- and identity-bound consumers.

mod access;
pub(crate) mod publication;
impl StoredUpstream {
    /// Resolve a configured name as evidence only. Never run a push by that
    /// name: another process can change checkout config after verification.
    pub(crate) fn verified_remote(&self, root: &std::path::Path) -> Result<String, String> {
        use crate::verifier::git;
        self.key().map_err(|e| e.to_string())?;
        if !self.role.split(',').any(|r| r == "publish_target") {
            return Err("This upstream is not a publication target.".into());
        }
        let matches = |url: &str| {
            let lower = url.to_ascii_lowercase();
            let (authority, repository) = if let Some(rest) = lower.strip_prefix("git@") {
                let Some((host, path)) = rest.split_once(':') else {
                    return false;
                };
                (format!("ssh://{host}"), path)
            } else if let Some(rest) = lower.strip_prefix("ssh://git@") {
                let Some((host, path)) = rest.split_once('/') else {
                    return false;
                };
                (format!("ssh://{host}"), path)
            } else if let Some(rest) = lower.strip_prefix("https://") {
                let Some((host, path)) = rest.split_once('/') else {
                    return false;
                };
                (format!("https://{host}"), path)
            } else {
                return false;
            };
            !authority.contains('@')
                && canonical_host(&authority).ok().as_ref() == Some(&self.host)
                && repository.strip_suffix(".git").unwrap_or(repository) == self.repository
        };
        let mut selected = None;
        for name in git(root, &["remote"])?.lines() {
            if name.starts_with('-') || !crate::forge::safe_part(name) {
                continue;
            }
            let raw = git(
                root,
                &["config", "--get-all", &format!("remote.{name}.url")],
            )?;
            if !raw.lines().any(matches) {
                continue;
            }
            if name == "origin" {
                return Err("The enrolled origin is not a secondary publication target.".into());
            }
            let fetch = git(root, &["remote", "get-url", "--all", name])?;
            let push = git(root, &["remote", "get-url", "--push", "--all", name])?;
            if !matches(&raw) || fetch != raw || push != raw || selected.is_some() {
                return Err("Ambiguous or rewritten secondary publication remote.".into());
            }
            selected = Some(name.to_owned());
        }
        selected.ok_or_else(|| "No configured remote matches this secondary upstream.".into())
    }
}
#[cfg(test)]
mod publish_remote_tests {
    use super::*;
    #[test]
    fn selected_remote_rejects_push_override_and_swap() {
        let repo = crate::fixture::DisposableRepo::new("verified-secondary-remote");
        let row = StoredUpstream {
            id: "mirror".into(),
            project_id: "project".into(),
            platform: "github".into(),
            host: "github.com".into(),
            repository: "owner/secondary".into(),
            role: "publish_target".into(),
            created_at: String::new(),
        };
        repo.git_ok(&[
            "remote",
            "add",
            "origin",
            "git@github.com:owner/primary.git",
        ]);
        repo.git_ok(&[
            "remote",
            "add",
            "mirror",
            "git@github.com:Owner/Secondary.git",
        ]);
        assert_eq!(row.verified_remote(&repo.root).unwrap(), "mirror");
        let mut mirror_only = row.clone();
        mirror_only.role = "mirror".into();
        assert!(mirror_only.verified_remote(&repo.root).is_err());
        repo.git_ok(&[
            "remote",
            "set-url",
            "--push",
            "mirror",
            "git@github.com:owner/primary.git",
        ]);
        assert!(row.verified_remote(&repo.root).is_err());
        repo.git_ok(&["config", "--unset", "remote.mirror.pushurl"]);
        repo.git_ok(&[
            "config",
            "url.https://other.example/.pushInsteadOf",
            "git@github.com:",
        ]);
        assert!(row.verified_remote(&repo.root).is_err());
        repo.git_ok(&[
            "remote",
            "set-url",
            "mirror",
            "git@github.com:owner/primary.git",
        ]);
        assert!(row.verified_remote(&repo.root).is_err());
    }
}

use crate::board::Project;
use crate::controller::Controller;
use crate::forge::{ForgeKind, Item};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::forge_store::upstreams::StoredUpstream;

/// How a refused upstream operation maps to an HTTP status at the route seam.
#[derive(Debug)]
pub(crate) enum UpstreamError {
    /// 400: the request is malformed or out of policy.
    Invalid(String),
    /// 409: the identity is already taken (duplicate or the primary).
    Conflict(String),
    /// 404: the project or upstream does not exist.
    Missing(String),
}

impl std::fmt::Display for UpstreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::Conflict(message) | Self::Missing(message) => {
                f.write_str(message)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Platform {
    GitHub,
    GitLab,
}

impl Platform {
    fn parse(value: &str) -> Result<Self, UpstreamError> {
        match value {
            "github" => Ok(Self::GitHub),
            "gitlab" => Ok(Self::GitLab),
            _ => Err(UpstreamError::Invalid(
                "Only github and gitlab upstreams are supported.".into(),
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UpstreamRole {
    Mirror,
    PublishTarget,
}

impl UpstreamRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::Mirror => "mirror",
            Self::PublishTarget => "publish_target",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "mirror" => Some(Self::Mirror),
            "publish_target" => Some(Self::PublishTarget),
            _ => None,
        }
    }
}

/// The POST /forge/upstreams request body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpstreamInput {
    pub platform: String,
    pub host: String,
    pub repository: String,
    pub roles: Vec<UpstreamRole>,
}

/// Canonical host: lowercase, no scheme, no trailing slash, no default port.
/// The per-segment check is the same `safe_part` the legacy forge remote
/// parser applies; no shell is involved.
fn canonical_host(raw: &str) -> Result<String, UpstreamError> {
    let invalid = || UpstreamError::Invalid("Enter a forge host name.".into());
    let lowered = raw.trim().to_ascii_lowercase();
    let (default_port, rest) = if let Some(rest) = lowered.strip_prefix("https://") {
        (443, rest)
    } else if let Some(rest) = lowered.strip_prefix("http://") {
        (80, rest)
    } else if let Some(rest) = lowered.strip_prefix("ssh://") {
        (22, rest)
    } else {
        // Without a scheme, an HTTPS forge host is the only sane reading.
        (443, lowered.as_str())
    };
    let rest = rest.strip_prefix("git@").unwrap_or(rest);
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() {
        return Err(invalid());
    }
    let (name, port) = match rest.rsplit_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (rest, None),
    };
    if name.len() > 253
        || !name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
    {
        return Err(invalid());
    }
    let mut host = name.to_string();
    if let Some(raw_port) = port {
        let parsed: u16 = raw_port.parse().map_err(|_| invalid())?;
        if parsed == 0 {
            return Err(invalid());
        }
        // A default port is not part of the identity; an explicit one is.
        if parsed != default_port {
            host = format!("{name}:{parsed}");
        }
    }
    let web = format!("https://{host}");
    if url::Url::parse(&web)
        .ok()
        .is_none_or(|u| u.origin().ascii_serialization() != web)
    {
        return Err(invalid());
    }
    Ok(host)
}

/// Canonical repository path: lowercase `owner/name` segments, no `.git`
/// suffix, no leading or trailing slashes. GitHub and GitLab both treat
/// repository paths case-insensitively (R7). GitHub keeps exactly two
/// segments; GitLab keeps nested groups.
fn canonical_repository(raw: &str, platform: Platform) -> Result<String, UpstreamError> {
    let invalid = || UpstreamError::Invalid("Enter the owner and name of the repository.".into());
    let lowered = raw.trim().to_ascii_lowercase();
    let trimmed = lowered.trim_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let segments: Vec<&str> = trimmed.split('/').collect();
    let shape_ok = match platform {
        Platform::GitHub => segments.len() == 2,
        Platform::GitLab => segments.len() >= 2,
    };
    if trimmed.is_empty() || !shape_ok || !segments.iter().all(|part| crate::forge::safe_part(part))
    {
        return Err(invalid());
    }
    Ok(trimmed.to_string())
}

/// The derived primary identity, when the enrolled origin resolves to a
/// legacy forge remote. A connected-forge origin, a missing origin, or an
/// origin that is not a valid legacy path has no derivable primary and
/// cannot collide with a secondary.
fn primary_identity(project: &Project) -> Option<(Platform, String, String)> {
    let item = Item::origin(project)?;
    let platform = match item.forge {
        ForgeKind::GitHub => Platform::GitHub,
        ForgeKind::GitLab => Platform::GitLab,
    };
    let host = canonical_host(&item.host).ok()?;
    let repository = canonical_repository(&item.repo, platform).ok()?;
    Some((platform, host, repository))
}

/// Opaque key that matches the stored upstream identity, in the style of the
/// connected forge repository key.
fn repository_key(platform: Platform, host: &str, repository: &str) -> String {
    format!("upstream:{}:{host}/{repository}", platform.as_str())
}

/// Credential binding for a secondary. The shipped forge consumers are
/// project-scoped, so this binding is scoped to the project AND the upstream
/// identity (R1): another project with the same identity resolves nothing.
fn credential_binding(project_id: &str, repository_key: &str) -> String {
    format!("{project_id}:{repository_key}")
}

/// The canonical role set: at least one role, sorted and deduplicated.
fn canonical_roles(roles: Vec<UpstreamRole>) -> Result<Vec<UpstreamRole>, UpstreamError> {
    if roles.is_empty() {
        return Err(UpstreamError::Invalid("Choose at least one role.".into()));
    }
    let sorted: std::collections::BTreeSet<UpstreamRole> = roles.into_iter().collect();
    Ok(sorted.into_iter().collect())
}

fn stored_roles(role: &str) -> Result<Vec<UpstreamRole>, String> {
    if role.is_empty() {
        return Ok(vec![]);
    }
    role.split(',')
        .map(UpstreamRole::parse)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| format!("Stored upstream role set is corrupt: {role}"))
}

fn join_roles(roles: &[UpstreamRole]) -> String {
    roles
        .iter()
        .map(|role| role.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

impl Controller {
    /// The stored secondaries of one project, in list order.
    pub(crate) fn forge_upstreams(&self, project_id: &str) -> Result<Vec<Value>, UpstreamError> {
        self.board
            .project(project_id)
            .map_err(|_| UpstreamError::Missing("The project does not exist.".into()))?;
        self.upstream_views(project_id)
            .map_err(UpstreamError::Invalid)
    }

    /// Register one secondary upstream for a project.
    pub(crate) fn add_forge_upstream(
        &self,
        project_id: &str,
        input: &UpstreamInput,
    ) -> Result<Value, UpstreamError> {
        let platform = Platform::parse(&input.platform)?;
        let host = canonical_host(&input.host)?;
        let repository = canonical_repository(&input.repository, platform)?;
        let roles = canonical_roles(input.roles.clone())?;
        let project = self
            .board
            .project(project_id)
            .map_err(|_| UpstreamError::Missing("The project does not exist.".into()))?;
        let identity = (platform, host.clone(), repository.clone());
        if primary_identity(&project).is_some_and(|primary| primary == identity) {
            return Err(UpstreamError::Conflict(
                "This upstream is the project's primary forge; add a different secondary.".into(),
            ));
        }
        let row = StoredUpstream {
            id: format!("fupd-{}", Uuid::new_v4()),
            project_id: project_id.to_string(),
            platform: platform.as_str().to_string(),
            host,
            repository,
            role: join_roles(&roles),
            created_at: chrono::Utc::now().to_rfc3339(),
        };
        match self
            .forge
            .insert_project_upstream(&row)
            .map_err(UpstreamError::Invalid)?
        {
            Some(row) => self
                .upstream_view(project_id, &row)
                .map_err(UpstreamError::Invalid),
            None => Err(UpstreamError::Conflict(
                "This upstream is already registered for the project.".into(),
            )),
        }
    }

    /// Remove one secondary upstream from a project.
    pub(crate) fn delete_forge_upstream(
        &self,
        project_id: &str,
        id: &str,
    ) -> Result<(), UpstreamError> {
        let _lock = self
            .forge
            .upstream_changes
            .lock()
            .map_err(|e| UpstreamError::Invalid(e.to_string()))?;
        let row = self.secondary(project_id, id)?;
        if self
            .forge_credentials
            .present_bound(&row.platform, &credential_binding(project_id, &row.key()?))
            .map_err(|e| UpstreamError::Invalid(e.to_string()))?
        {
            return Err(UpstreamError::Conflict(
                "Remove the upstream token before deleting the upstream.".into(),
            ));
        }
        if self
            .forge
            .delete_project_upstream(project_id, id)
            .map_err(UpstreamError::Invalid)?
        {
            Ok(())
        } else {
            Err(UpstreamError::Missing(
                "No such upstream for this project.".into(),
            ))
        }
    }

    /// The additive `secondaries` list for /forge/source. This never touches
    /// the `{github, connected}` keys.
    pub(crate) fn forge_upstream_secondaries(
        &self,
        project_id: &str,
    ) -> Result<Vec<Value>, String> {
        self.upstream_views(project_id)
    }

    fn upstream_views(&self, project_id: &str) -> Result<Vec<Value>, String> {
        let rows = self.forge.upstreams_for_project(project_id)?;
        let mut views = Vec::with_capacity(rows.len());
        for row in &rows {
            views.push(self.upstream_view(project_id, row)?);
        }
        Ok(views)
    }

    fn upstream_view(&self, project_id: &str, row: &StoredUpstream) -> Result<Value, String> {
        let platform =
            Platform::parse(&row.platform).map_err(|err: UpstreamError| err.to_string())?;
        let roles = stored_roles(&row.role)?;
        let key = repository_key(platform, &row.host, &row.repository);
        let binding = credential_binding(project_id, &key);
        let stored = self
            .forge_credentials
            .present_bound(platform.as_str(), &binding)
            .map_err(|err| err.to_string())?;
        Ok(json!({
            "id": row.id,
            "platform": platform.as_str(),
            "host": row.host,
            "repository": row.repository,
            "repository_key": key,
            "roles": roles.iter().map(|role| role.as_str()).collect::<Vec<_>>(),
            "credential_stored": stored,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_host_normalises_scheme_case_and_default_ports() {
        for (raw, expected) in [
            ("github.com", "github.com"),
            ("HTTPS://GitHub.COM:443/", "github.com"),
            ("github.com:443", "github.com"),
            ("git@GitHub.COM", "github.com"),
            ("ssh://git@gitlab.example.com:22/", "gitlab.example.com"),
            ("http://gitlab.example.com:80/", "gitlab.example.com"),
            ("gitlab.example.com:8443", "gitlab.example.com:8443"),
            ("  github.com/  ", "github.com"),
        ] {
            assert_eq!(canonical_host(raw).unwrap(), expected, "{raw}");
        }
        for raw in [
            "",
            "   ",
            "github com",
            "git@github.com:org/repo",
            "github.com:abc",
            "github.com:0",
            "github..com",
            ".github.com",
            "user@github.com",
            "github.com:443:443",
        ] {
            assert!(canonical_host(raw).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn canonical_repository_normalises_case_and_suffix_per_platform() {
        for (raw, platform, expected) in [
            ("/Org/Repo.GIT/", Platform::GitHub, "org/repo"),
            ("org/repo", Platform::GitHub, "org/repo"),
            (
                "Group/Sub-group/Project.GIT",
                Platform::GitLab,
                "group/sub-group/project",
            ),
            ("group/project.git", Platform::GitLab, "group/project"),
        ] {
            assert_eq!(
                canonical_repository(raw, platform).unwrap(),
                expected,
                "{raw}"
            );
        }
        for (raw, platform) in [
            ("", Platform::GitHub),
            ("onename", Platform::GitHub),
            ("org//repo", Platform::GitHub),
            ("org/repo/extra", Platform::GitHub),
            ("org/re po", Platform::GitHub),
            ("org/repo%2Fname", Platform::GitLab),
            ("/", Platform::GitLab),
        ] {
            assert!(canonical_repository(raw, platform).is_err(), "{raw:?}");
        }
    }

    #[test]
    fn role_sets_are_canonical_and_nonempty() {
        use UpstreamRole::{Mirror, PublishTarget};
        let roles: Vec<UpstreamRole> = vec![PublishTarget, Mirror, Mirror];
        assert_eq!(canonical_roles(roles).unwrap(), vec![Mirror, PublishTarget]);
        assert!(canonical_roles(vec![]).is_err());
        assert_eq!(
            stored_roles("mirror,publish_target").unwrap(),
            vec![Mirror, PublishTarget]
        );
        assert!(stored_roles("mirror,").is_err());
        assert!(stored_roles("admin").is_err());
    }

    #[test]
    fn secondary_credential_stored_follows_the_project_and_identity_binding() {
        let controller =
            Controller::open_fixture(&Controller::scratch("forge-upstreams-credentials"), 1)
                .unwrap();
        let project = controller.board.create_project("Upstreams").unwrap();
        let other = controller.board.create_project("Other").unwrap();
        let input = UpstreamInput {
            platform: "github".into(),
            host: "github.com".into(),
            repository: "org/repo".into(),
            roles: vec![UpstreamRole::Mirror],
        };
        controller.add_forge_upstream(&project.id, &input).unwrap();
        controller.add_forge_upstream(&other.id, &input).unwrap();
        controller
            .add_forge_upstream(
                &project.id,
                &UpstreamInput {
                    repository: "org/other".into(),
                    ..input
                },
            )
            .unwrap();
        // Nothing is stored yet.
        for view in controller.forge_upstreams(&project.id).unwrap() {
            assert_eq!(view["credential_stored"], json!(false));
        }
        // Store a token bound to the first project's upstream identity.
        let key = repository_key(Platform::GitHub, "github.com", "org/repo");
        assert_eq!(key, "upstream:github:github.com/org/repo");
        let binding = credential_binding(&project.id, &key);
        controller
            .forge_credentials
            .put_bound("github", &binding, "fixture-token")
            .unwrap();
        let views = controller.forge_upstreams(&project.id).unwrap();
        let repo = views
            .iter()
            .find(|view| view["repository"] == json!("org/repo"))
            .unwrap();
        assert_eq!(repo["credential_stored"], json!(true));
        // The same identity under another project sees nothing (R1).
        let other_views = controller.forge_upstreams(&other.id).unwrap();
        assert_eq!(other_views[0]["credential_stored"], json!(false));
        // A different identity on the first project sees nothing either.
        let other_repo = views
            .iter()
            .find(|view| view["repository"] == json!("org/other"))
            .unwrap();
        assert_eq!(other_repo["credential_stored"], json!(false));
        // The stored token resolves only for the exact project+identity key.
        assert_eq!(
            controller
                .forge_credentials
                .resolve_bound("github", &binding)
                .unwrap()
                .as_deref(),
            Some("fixture-token")
        );
    }
}
