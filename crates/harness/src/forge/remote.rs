//! Validated forge references used by the reader, publisher and activity feed.

use super::{ForgeKind, Target};
use crate::board::Project;
use crate::forge_instances::ForgeInstances;
use crate::forge_store::{ForgeLink, ForgeLinkKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Pull {
    pub pr: u64,
    pub url: String,
    pub host: String,
    pub path: String,
    pub branch: String,
    pub kind: ForgeKind,
}

pub(crate) fn safe_part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The validated web host, repository path and explicit SSH port of the origin.
fn project_remote(project: &Project) -> Result<(String, String, Option<u16>), String> {
    let instances = ForgeInstances::from_env().map_err(|err| err.to_string())?;
    let local;
    let origin = if let Some(url) = &project.git_url {
        url
    } else {
        let (origins, effective) = crate::git_projects::legacy_checkout_origins(project)?;
        for raw in origins.iter().filter(|url| url.as_str() != effective) {
            // Legacy names like `work:owner/repo.git` may be rewritten by
            // Git. Check their authority too; a rewrite cannot remove a
            // configured host from the connected-forge boundary.
            let scp;
            let original = match raw.split_once(':') {
                Some((name, path)) if safe_part(name) && !path.starts_with("//") => {
                    scp = format!("git@{raw}");
                    &scp
                }
                _ => raw,
            };
            require_legacy_origin(&instances, original)?;
        }
        local = effective;
        &local
    };
    require_legacy_origin(&instances, origin)?;
    let (host, path, _) =
        crate::gitlab::parse_gitlab_url(origin).map_err(|_| "invalid forge remote")?;
    let authority = host.trim_start_matches("git@");
    // Only an ssh:// origin can name a port. A port on a web origin stays
    // invalid because the CLI transports cannot use it.
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) if origin.trim().starts_with("ssh://") => {
            let port = Some(port)
                .filter(|port| port.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|port| port.parse::<u16>().ok())
                .filter(|port| *port != 0)
                .ok_or("invalid forge remote")?;
            (host, Some(port))
        }
        _ => (authority, None),
    };
    let host = host.to_ascii_lowercase();
    if host.starts_with('-') || !host.split('.').all(safe_part) || !path.split('/').all(safe_part) {
        return Err("invalid forge remote".into());
    }
    Ok((host, path, port))
}

fn require_legacy_origin(instances: &ForgeInstances, origin: &str) -> Result<(), String> {
    if instances
        .resolve(origin)
        .map_err(|err| err.to_string())?
        .is_some()
    {
        return Err(
            "This connected forge does not support Entropy publication or forge wait yet.".into(),
        );
    }
    Ok(())
}

impl Pull {
    pub(crate) fn from_project(project: &Project, input: &Value) -> Result<Self, String> {
        let (host, path, _) = project_remote(project)?;
        let kind = kind_for_host(&host);
        let base = change_prefix(kind, &host, &path);
        let number = input
            .as_u64()
            .or_else(|| input.as_str().and_then(|text| text.parse().ok()))
            .or_else(|| {
                let input = input.as_str()?;
                let (prefix, number) = input.trim_end_matches('/').rsplit_once('/')?;
                let prefix = format!("{prefix}/");
                // GitHub and GitLab paths are unique without regard to
                // case, so a different spelling is the same project.
                if prefix.eq_ignore_ascii_case(&base) {
                    number.parse().ok()
                } else {
                    None
                }
            })
            .filter(|number| *number > 0)
            .ok_or("pr must be a positive number or a PR/MR URL on the project's own remote")?;
        Ok(Pull {
            pr: number,
            url: format!("{base}{number}"),
            host,
            path,
            branch: project
                .default_branch
                .clone()
                .unwrap_or_else(|| "main".into()),
            kind,
        })
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Destination {
    pub host: String,
    pub target: Target,
    pub kind: ForgeKind,
}

impl Destination {
    pub(crate) fn from_project(project: &Project) -> Option<Self> {
        let (host, path, ssh_port) = project_remote(project).ok()?;
        let kind = kind_for_host(&host);
        if kind == ForgeKind::GitHub && path.split('/').count() != 2 {
            return None;
        }
        let branch = project.default_branch.clone()?;
        // The branch becomes a ref and a gh argument, never an option.
        if branch.starts_with('-')
            || !branch.split('/').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                    && !part.starts_with('.')
                    && !part.ends_with('.')
                    && !part.contains("..")
                    && !part.ends_with(".lock")
            })
        {
            return None;
        }
        Some(Self {
            host,
            kind,
            target: Target {
                ssh_port,
                ..Target::new(path, branch)
            },
        })
    }

    pub(crate) fn pull(&self, number: u64) -> Pull {
        let path = &self.target.project_id;
        let host = &self.host;
        Pull {
            pr: number,
            url: format!("{}{number}", change_prefix(self.kind, host, path)),
            host: host.clone(),
            path: path.clone(),
            branch: self.target.branch.clone(),
            kind: self.kind,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub forge: ForgeKind,
    pub host: String,
    pub repo: String,
    pub kind: ForgeLinkKind,
    pub number: u64,
}

impl Item {
    pub(crate) fn origin(project: &Project) -> Option<Self> {
        let (host, repo, _) = project_remote(project).ok()?;
        Some(Self {
            forge: kind_for_host(&host),
            host,
            repo,
            kind: ForgeLinkKind::Issue,
            number: 0,
        })
    }

    pub(crate) fn github(
        project: &Project,
        kind: ForgeLinkKind,
        number: u64,
    ) -> Result<Self, String> {
        let (host, repo, _) = project_remote(project)?;
        let forge = kind_for_host(&host);
        if forge != ForgeKind::GitHub || repo.split('/').count() != 2 {
            return Err("The project does not have a GitHub remote.".into());
        }
        Ok(Self {
            forge,
            host,
            repo: repo.to_ascii_lowercase(),
            kind,
            number,
        })
    }

    pub(crate) fn is_controller_author(
        &self,
        name: &str,
        identity: &str,
        account: Option<&str>,
    ) -> bool {
        name.eq_ignore_ascii_case(identity)
            || (self.forge == ForgeKind::GitLab
                && account.is_some_and(|account| name.eq_ignore_ascii_case(account)))
    }

    pub(crate) fn from_link(link: &ForgeLink) -> Option<Self> {
        if link.connected_provider().is_some() || link.gitlab_project.starts_with("upstream:") {
            return None;
        }
        let url = reqwest::Url::parse(&link.web_url).ok()?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
        {
            return None;
        }
        let host = url.host_str()?.to_owned();
        if !host.split('.').all(safe_part) {
            return None;
        }
        let forge = kind_for_host(&host);
        let (prefix, number) = url.path().trim_matches('/').rsplit_once('/')?;
        let number: u64 = number.parse().ok()?;
        if number == 0 || number != link.iid {
            return None;
        }
        let repo = prefix.strip_suffix(marker(forge, link.kind))?;
        if repo.split('/').count() < 2
            || (forge == ForgeKind::GitHub && repo.split('/').count() != 2)
            || !repo.split('/').all(safe_part)
        {
            return None;
        }
        Some(Self {
            forge,
            host,
            repo: if forge == ForgeKind::GitHub {
                repo.to_ascii_lowercase()
            } else {
                repo.into()
            },
            kind: link.kind,
            number,
        })
    }

    pub(crate) fn url(&self) -> String {
        format!(
            "https://{}/{}{}/{}",
            self.host,
            self.repo,
            marker(self.forge, self.kind),
            self.number
        )
    }

    pub(crate) fn activity_url(&self, value: &str) -> String {
        reqwest::Url::parse(value)
            .ok()
            .filter(|url| {
                url.scheme() == "https"
                    && url.host_str() == Some(&self.host)
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.port().is_none()
            })
            .map(|mut url| {
                // A link is location data, not a channel for query credentials.
                url.set_query(None);
                String::from(url)
            })
            .unwrap_or_else(|| self.url())
    }

    pub(crate) fn key(&self) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            match self.forge {
                ForgeKind::GitHub => "github",
                ForgeKind::GitLab => "gitlab",
            },
            self.host,
            self.repo,
            self.kind.as_str(),
            self.number
        )
    }
}

fn kind_for_host(host: &str) -> ForgeKind {
    if host == "github.com" {
        ForgeKind::GitHub
    } else {
        ForgeKind::GitLab
    }
}

fn marker(forge: ForgeKind, kind: ForgeLinkKind) -> &'static str {
    match (forge, kind) {
        (ForgeKind::GitHub, ForgeLinkKind::Issue) => "/issues",
        (ForgeKind::GitHub, ForgeLinkKind::MergeRequest) => "/pull",
        (ForgeKind::GitLab, ForgeLinkKind::Issue) => "/-/issues",
        (ForgeKind::GitLab, ForgeLinkKind::MergeRequest) => "/-/merge_requests",
    }
}

fn change_prefix(kind: ForgeKind, host: &str, path: &str) -> String {
    format!(
        "https://{host}/{path}{}/",
        marker(kind, ForgeLinkKind::MergeRequest)
    )
}

pub(crate) fn github_remote(project: &Project) -> Option<String> {
    let (host, repo, _) = project_remote(project).ok()?;
    (kind_for_host(&host) == ForgeKind::GitHub).then_some(repo)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_origin(url: &str) -> Project {
        Project {
            id: "project".into(),
            name: "Test project".into(),
            created_at: chrono::Utc::now(),
            directory: None,
            ssh_location: None,
            git_url: Some(url.into()),
            default_branch: Some("main".into()),
            instructions: Vec::new(),
        }
    }

    #[test]
    fn ssh_port_stays_on_the_push_address_only() {
        for (origin, push, port) in [
            (
                "ssh://git@git.space.home:2222/quaternion/Entropy.git",
                "ssh://git@git.space.home:2222/quaternion/Entropy.git",
                Some(2222),
            ),
            (
                "ssh://git.space.home:2222/quaternion/Entropy",
                "ssh://git@git.space.home:2222/quaternion/Entropy.git",
                Some(2222),
            ),
            (
                "ssh://git@gitlab.example/group/project.git",
                "ssh://git@gitlab.example/group/project.git",
                None,
            ),
            (
                "git@gitlab.example:group/project.git",
                "ssh://git@gitlab.example/group/project.git",
                None,
            ),
            (
                "https://gitlab.example/group/project.git",
                "ssh://git@gitlab.example/group/project.git",
                None,
            ),
        ] {
            let dest = Destination::from_project(&with_origin(origin)).expect(origin);
            assert!(!dest.host.contains(':'), "{origin}: {}", dest.host);
            assert_eq!(dest.target.ssh_port, port, "{origin}");
            assert_eq!(crate::forge_cli::push_repo(&dest), push, "{origin}");
            assert_eq!(
                dest.pull(3).url,
                format!(
                    "https://{}/{}/-/merge_requests/3",
                    dest.host, dest.target.project_id
                )
            );
            let stored = serde_json::to_value(&dest).unwrap();
            assert_eq!(serde_json::from_value::<Destination>(stored).unwrap(), dest);
        }
        let old: Destination = serde_json::from_value(serde_json::json!({
            "host": "gitlab.example", "kind": "GitLab",
            "target": {"project_id": "group/project", "branch": "main"}
        }))
        .unwrap();
        assert_eq!(old.target.ssh_port, None);
    }

    #[test]
    fn unsafe_origins_have_no_destination() {
        for origin in [
            "ssh://git@git.space.home:0/group/project.git",
            "ssh://git@git.space.home:65536/group/project.git",
            "ssh://git@git.space.home:+22/group/project.git",
            "ssh://git@git.space.home:/group/project.git",
            "ssh://git@git.space.home:22:23/group/project.git",
            "ssh://git@-oProxyCommand:2222/group/project.git",
            "ssh://-oProxyCommand/group/project.git",
            "ssh://git:secret@git.space.home:2222/group/project.git",
            "ssh://git:2222@git.space.home/group/project.git",
            "ssh://user@git.space.home:2222/group/project.git",
            "https://git.space.home:8443/group/project.git",
            "https://user:secret@git.space.home/group/project.git",
        ] {
            assert!(
                Destination::from_project(&with_origin(origin)).is_none(),
                "{origin}"
            );
        }
    }

    #[test]
    fn merge_request_url_case_does_not_change_the_project() {
        let project = with_origin("ssh://git@git.space.home:2222/Quaternion/entropy.git");
        let url = "https://git.space.home/quaternion/Entropy/-/merge_requests/4";
        assert_eq!(
            Pull::from_project(&project, &serde_json::json!(url))
                .unwrap()
                .pr,
            4
        );
        let other = "https://git.space.home/quaternion/Entropy2/-/merge_requests/4";
        assert!(Pull::from_project(&project, &serde_json::json!(other)).is_err());
    }

    #[test]
    fn codeberg_origin_is_not_a_legacy_forge() {
        let mut project = Project {
            id: "project".into(),
            name: "Test project".into(),
            created_at: chrono::Utc::now(),
            directory: None,
            git_url: Some("git@codeberg.org:owner/repository.git".into()),
            default_branch: Some("main".into()),
            instructions: Vec::new(),
            ssh_location: None,
        };
        assert!(Destination::from_project(&project).is_none());
        assert!(Pull::from_project(&project, &serde_json::json!(1)).is_err());
        assert!(Item::origin(&project).is_none());

        project.git_url = Some("https://gitlab.example/owner/repository.git".into());
        assert_eq!(
            Destination::from_project(&project).unwrap().kind,
            ForgeKind::GitLab
        );
        assert!(Pull::from_project(&project, &serde_json::json!(1)).is_ok());
        assert!(Item::origin(&project).is_some());
    }

    #[test]
    fn legacy_forge_resolves_nested_checkouts_and_safe_git_aliases() {
        let repo = crate::fixture::DisposableRepo::new("legacy-forge-origin");
        let nested = repo.root.canonicalize().unwrap().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let project = Project {
            id: "project".into(),
            name: "Test project".into(),
            created_at: chrono::Utc::now(),
            directory: Some(nested.to_str().unwrap().into()),
            git_url: None,
            default_branch: Some("main".into()),
            instructions: Vec::new(),
            ssh_location: None,
        };
        repo.git_ok(&["remote", "add", "origin", "https://github.com/org/repo.git"]);
        assert_eq!(github_remote(&project).as_deref(), Some("org/repo"));
        assert_eq!(
            Destination::from_project(&project).unwrap().kind,
            ForgeKind::GitHub
        );

        repo.git_ok(&[
            "config",
            "url.https://gitlab.example/.insteadOf",
            "example:",
        ]);
        repo.git_ok(&["remote", "set-url", "origin", "example:org/repo.git"]);
        assert_eq!(
            Destination::from_project(&project).unwrap().host,
            "gitlab.example"
        );

        repo.git_ok(&["config", "url.https://codeberg.org/.insteadOf", "other:"]);
        repo.git_ok(&["remote", "set-url", "origin", "other:org/repo.git"]);
        assert!(Destination::from_project(&project).is_none());

        repo.git_ok(&[
            "config",
            "--add",
            "url.https://codeberg.org/.insteadOf",
            "https://github.com/",
        ]);
        repo.git_ok(&[
            "remote",
            "set-url",
            "origin",
            "https://github.com/org/repo.git",
        ]);
        assert!(Destination::from_project(&project).is_none());

        repo.git_ok(&[
            "config",
            "url.https://gitlab.example/.insteadOf",
            "https://codeberg.org/",
        ]);
        repo.git_ok(&[
            "remote",
            "set-url",
            "origin",
            "https://codeberg.org/org/repo.git",
        ]);
        assert!(Destination::from_project(&project).is_none());
        assert!(Item::origin(&project).is_none());
    }
}
