//! Trusted host configuration and enrolled clone-origin matching for Gitea-compatible forges.
//!
//! The controller reads `ENTROPY_FORGE_INSTANCES` as a JSON array. Each entry
//! sets `kind` (`forgejo` or `gitea`), an HTTPS `base_url`, and an optional
//! `ssh_base_url`. Codeberg has a fixed instance. Credentials are not part
//! of the registry.

use crate::forge::gitea_api::{ApiError, Instance, RepoPath};
use crate::forge::safe_part;
use serde::Deserialize;
use std::env;
use std::fmt;
use url::{Host, Url};

const CONFIG_ENV: &str = "ENTROPY_FORGE_INSTANCES";
const CODEBERG_URL: &str = "https://codeberg.org/";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum InstanceKind {
    Forgejo,
    Gitea,
    #[serde(skip)]
    Codeberg,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigEntry {
    kind: InstanceKind,
    base_url: String,
    ssh_base_url: Option<String>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ConfigError;

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Invalid ENTROPY_FORGE_INSTANCES configuration.")
    }
}

impl std::error::Error for ConfigError {}

#[derive(Clone, Copy, Debug)]
pub(crate) struct OriginError;

impl fmt::Display for OriginError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(
            "The enrolled Git origin does not identify a repository on a configured forge base.",
        )
    }
}

impl std::error::Error for OriginError {}

#[derive(Clone)]
struct ConfiguredForge {
    kind: InstanceKind,
    instance: Instance,
    bases: Vec<Endpoint>,
}

#[derive(Clone)]
pub(crate) struct ForgeInstances {
    instances: Vec<ConfiguredForge>,
}

pub(crate) struct MatchedForge<'a> {
    forge: &'a ConfiguredForge,
    repo: RepoPath,
}

impl ForgeInstances {
    pub(crate) fn from_env() -> Result<Self, ConfigError> {
        match env::var(CONFIG_ENV) {
            Ok(config) => Self::parse_config(Some(&config), Instance::parse),
            Err(env::VarError::NotPresent) => Self::parse_config(None, Instance::parse),
            Err(env::VarError::NotUnicode(_)) => Err(ConfigError),
        }
    }

    fn parse_config(
        input: Option<&str>,
        parse_instance: fn(&str) -> Result<Instance, ApiError>,
    ) -> Result<Self, ConfigError> {
        let entries: Vec<ConfigEntry> =
            serde_json::from_str(input.unwrap_or("[]")).map_err(|_| ConfigError)?;
        let codeberg = ConfiguredForge {
            kind: InstanceKind::Codeberg,
            instance: Instance::parse(CODEBERG_URL).map_err(|_| ConfigError)?,
            bases: [CODEBERG_URL, "ssh://git@codeberg.org/", "git@codeberg.org:"]
                .into_iter()
                .map(Endpoint::parse_base)
                .collect::<Result<_, _>>()?,
        };
        let mut instances = vec![codeberg];
        for entry in entries {
            let instance = parse_instance(&entry.base_url).map_err(|_| ConfigError)?;
            let mut bases = vec![Endpoint::parse_base(&entry.base_url)?];
            if let Some(ssh) = entry.ssh_base_url {
                let base = Endpoint::parse_base(&ssh)?;
                if !matches!(base.transport, Transport::Ssh | Transport::Scp) {
                    return Err(ConfigError);
                }
                bases.push(base);
            }
            if instances.iter().any(|known| {
                bases.iter().any(|base| {
                    (known.kind == InstanceKind::Codeberg
                        && known.bases.iter().any(|other| other.host == base.host))
                        || known.bases.contains(base)
                })
            }) {
                return Err(ConfigError);
            }
            instances.push(ConfiguredForge {
                kind: entry.kind,
                instance,
                bases,
            });
        }
        Ok(Self { instances })
    }

    #[cfg(test)]
    pub(crate) fn parse_fixture(config: &str) -> Result<Self, ConfigError> {
        Self::parse_config(Some(config), |url| {
            Instance::parse(url).or_else(|_| Instance::parse_fixture(url))
        })
    }

    /// For error reporting only. A recognized host does not establish an
    /// enrolled repository; use `resolve` for that. `false` does not imply
    /// that the origin is valid or that a repository is configured elsewhere.
    pub(crate) fn recognizes_origin_host(&self, origin: &str) -> bool {
        let host = Endpoint::parse(origin).ok().map(|endpoint| endpoint.host);
        let host = host.or_else(|| {
            // For a standard URL, the authority may be clear even if the
            // transport, credentials, query, or repository path is unsupported.
            // Do not try to recover a host from a malformed SCP or local path.
            let (_, rest) = origin.split_once("://")?;
            if rest.starts_with('/')
                || origin.contains('\\')
                || origin.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return None;
            }
            let url = Url::parse(origin).ok()?;
            if url.scheme() == "file" {
                return None;
            }
            Host::parse(url.host_str()?).ok()
        });
        host.is_some_and(|host| {
            self.instances
                .iter()
                .flat_map(|forge| &forge.bases)
                .any(|base| base.recognizes_host(&host))
        })
    }

    /// Accept only a raw enrolled origin. `Ok(None)` is reserved for hosts
    /// outside this registry; invalid origins on configured hosts cannot fall
    /// through to a different forge adapter.
    pub(crate) fn resolve(&self, origin: &str) -> Result<Option<MatchedForge<'_>>, OriginError> {
        let origin = Endpoint::parse(origin)?;
        let mut known_host = false;
        let mut best = None;
        for forge in &self.instances {
            for base in &forge.bases {
                known_host |= base.recognizes_host(&origin.host);
                let Some(repo) = base.repo_suffix(&origin) else {
                    continue;
                };
                let length = base.path.len();
                if let Some((previous, _, _)) = best {
                    if previous > length {
                        continue;
                    }
                    if previous == length {
                        return Err(OriginError);
                    }
                }
                best = Some((length, forge, repo));
            }
        }
        let Some((_, forge, path)) = best else {
            return if known_host {
                Err(OriginError)
            } else {
                Ok(None)
            };
        };
        // Do not retry a shorter base if the best base has an invalid repo.
        let path = path.strip_suffix('/').unwrap_or(path);
        let repo =
            RepoPath::parse(path.strip_suffix(".git").unwrap_or(path)).map_err(|_| OriginError)?;
        Ok(Some(MatchedForge { forge, repo }))
    }
}

impl MatchedForge<'_> {
    pub(crate) fn kind(&self) -> InstanceKind {
        self.forge.kind
    }

    pub(crate) fn instance(&self) -> &Instance {
        &self.forge.instance
    }

    pub(crate) fn repo(&self) -> &RepoPath {
        &self.repo
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Transport {
    Https,
    Http,
    Ssh,
    Scp,
}

#[derive(Clone, Eq, PartialEq)]
struct Endpoint {
    transport: Transport,
    host: Host,
    port: u16,
    user: String,
    path: String,
}

impl Endpoint {
    fn parse(input: &str) -> Result<Self, OriginError> {
        if input.contains(['\\', '?', '#', '%'])
            || input.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(OriginError);
        }
        let (transport, authority, path) = if let Some((scheme, rest)) = input.split_once("://") {
            let transport = match scheme.to_ascii_lowercase().as_str() {
                "https" => Transport::Https,
                "http" => Transport::Http,
                "ssh" => Transport::Ssh,
                _ => return Err(OriginError),
            };
            let (authority, path) = rest
                .find('/')
                .map_or((rest, "/"), |index| rest.split_at(index));
            (transport, authority, path)
        } else {
            let (user, rest) = input.split_once('@').ok_or(OriginError)?;
            let separator = if let Some(ip) = rest.strip_prefix('[') {
                ip.find("]:").map(|index| index + 2)
            } else {
                rest.find(':')
            }
            .ok_or(OriginError)?;
            let (authority, path) = input.split_at(user.len() + 1 + separator);
            (Transport::Scp, authority, &path[1..])
        };
        if authority.is_empty() || authority.ends_with(':') || authority.contains('/') {
            return Err(OriginError);
        }
        let (scheme, default_port) = match transport {
            Transport::Https => ("https", 443),
            Transport::Http => ("http", 80),
            Transport::Ssh | Transport::Scp => ("ssh", 22),
        };
        let mut raw_address = authority;
        if let Some((user, address)) = authority.split_once('@') {
            if !matches!(transport, Transport::Ssh | Transport::Scp)
                || !safe_part(user)
                || address.contains('@')
            {
                return Err(OriginError);
            }
            raw_address = address;
        }
        // Parse only the authority. In particular, do not let Url normalize
        // away empty or dot segments in the enrolled repository path.
        let url = Url::parse(&format!("{scheme}://{authority}")).map_err(|_| OriginError)?;
        let host = Host::parse(url.host_str().ok_or(OriginError)?).map_err(|_| OriginError)?;
        if matches!(&host, Host::Ipv4(ip)
            if raw_address.split(':').next() != Some(ip.to_string().as_str()))
        {
            // Do not equate alternate IPv4 spellings that different Git
            // transports or system resolvers might interpret differently.
            return Err(OriginError);
        }
        let port = url.port().unwrap_or(default_port);
        if port == 0 {
            return Err(OriginError);
        }
        Ok(Self {
            transport,
            host,
            port,
            user: url.username().to_owned(),
            path: path.to_owned(),
        })
    }

    fn parse_base(input: &str) -> Result<Self, ConfigError> {
        let mut base = Self::parse(input).map_err(|_| ConfigError)?;
        if matches!(&base.host, Host::Domain(host) if host.ends_with('.')) {
            return Err(ConfigError);
        }
        if !matches!(base.path.as_str(), "" | "/") {
            let path = base.path.strip_prefix('/').unwrap_or(&base.path);
            let path = path.strip_suffix('/').unwrap_or(path);
            if !path.split('/').all(|segment| {
                !matches!(segment, "" | "." | "..")
                    && segment
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.~".contains(&b))
            }) {
                return Err(ConfigError);
            }
            if !base.path.ends_with('/') {
                base.path.push('/');
            }
        }
        Ok(base)
    }

    fn recognizes_host(&self, host: &Host) -> bool {
        match (&self.host, host) {
            (Host::Domain(configured), Host::Domain(enrolled)) => {
                configured == enrolled.trim_end_matches('.')
            }
            _ => &self.host == host,
        }
    }

    fn repo_suffix<'a>(&self, origin: &'a Self) -> Option<&'a str> {
        if self.transport != origin.transport
            || self.host != origin.host
            || self.port != origin.port
            || self.user != origin.user
            || (self.transport == Transport::Scp
                && self.path.starts_with('/') != origin.path.starts_with('/'))
        {
            return None;
        }
        origin.path.strip_prefix(&self.path).or_else(|| {
            // The base itself is not a repository, including without a
            // trailing slash. It must still block a shorter matching base.
            (self.path.strip_suffix('/') == Some(origin.path.as_str())).then_some("")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTANCES: &str = r#"[
        {
            "kind": "gitea",
            "base_url": "https://forge.example:8443/"
        },
        {
            "kind": "forgejo",
            "base_url": "https://Forge.Example:8443/teams/forge/",
            "ssh_base_url": "ssh://vcs@ssh.example:2222/repos/forge/"
        },
        {
            "kind": "gitea",
            "base_url": "https://forge.example:8443/other",
            "ssh_base_url": "git@ssh.example:other"
        }
    ]"#;

    #[test]
    fn diagnostic_host_recognition_does_not_require_or_grant_an_exact_match() {
        let registry = ForgeInstances::parse_fixture(INSTANCES).unwrap();
        for origin in [
            "https://FORGE.example/teams/forge/owner/repo.git",
            "https://forge.example:8443/other/one/too/deep",
            "https://forge.example:8443/other/owner/%2E%2E",
            "https://example-user@forge.example:8443/other/owner/repo?x=y",
            "git://forge.example/owner/repo.git",
            "ssh://git@ssh.example:2288/owner/repo.git",
            "git@ssh.example:wrong-prefix/owner/repo.git",
            "https://CODEBERG.org.:8443/owner/repo.git",
        ] {
            assert!(registry.recognizes_origin_host(origin), "{origin}");
            assert!(registry.resolve(origin).is_err(), "{origin}");
        }
        for origin in [
            "https://forge.example.evil.test/owner/repo.git",
            "https://forge.example@unconfigured.example/owner/repo.git",
            "https://unconfigured.example/path/codeberg.org",
            "https://forge.example:invalid/path",
            "https:///forge.example/path",
            "git@ssh.example/ignored:owner/repo.git",
            "git@alias:owner/repo.git",
            "file://forge.example/path",
            "/local/forge.example/git",
        ] {
            assert!(!registry.recognizes_origin_host(origin), "{origin}");
        }
    }

    #[test]
    fn exact_clone_bases_use_only_the_configured_instance() {
        let registry = ForgeInstances::parse_fixture(INSTANCES).unwrap();
        for origin in [
            "https://forge.example:8443/teams/forge/owner/repo.git",
            "ssh://vcs@SSH.example:2222/repos/forge/owner/repo.git",
        ] {
            let matched = registry.resolve(origin).unwrap().unwrap();
            assert_eq!(matched.kind(), InstanceKind::Forgejo);
            assert_eq!(
                matched.instance().as_url().as_str(),
                "https://forge.example:8443/teams/forge"
            );
            assert_eq!(matched.repo(), &RepoPath::parse("owner/repo").unwrap());
        }
        let matched = registry
            .resolve("git@SSH.example:other/owner/repo.git")
            .unwrap()
            .unwrap();
        assert_eq!(matched.kind(), InstanceKind::Gitea);
        assert_eq!(
            matched.instance().as_url().as_str(),
            "https://forge.example:8443/other"
        );
        let ipv6 = ForgeInstances::parse_fixture(
            r#"[{"kind":"gitea","base_url":"https://[2001:db8::10]:9443/forge",
                 "ssh_base_url":"ssh://git@[2001:db8::20]:2222/mirror"}]"#,
        )
        .unwrap();
        let matched = ipv6
            .resolve("ssh://git@[2001:db8:0:0::20]:2222/mirror/owner/repo.git")
            .unwrap()
            .unwrap();
        assert_eq!(
            matched.instance().as_url().as_str(),
            "https://[2001:db8::10]:9443/forge"
        );
        assert_eq!(matched.repo(), &RepoPath::parse("owner/repo").unwrap());
    }

    #[test]
    fn configured_hosts_fail_closed_without_an_exact_unambiguous_repo() {
        let registry = ForgeInstances::parse_fixture(INSTANCES).unwrap();
        for origin in [
            "https://forge.example/teams/forge/owner/repo.git",
            "http://forge.example:8443/teams/forge/owner/repo.git",
            "https://forge.example.:8443/teams/forge/owner/repo.git",
            "https://forge.example:8443/teams/forge-name/owner/repo.git",
            "https://forge.example:8443/teams/forge",
            "https://forge.example:8443/teams/forge/owner",
            "https://forge.example:8443/teams/forge/nested/owner/repo.git",
            "https://forge.example:8443/other/owner",
            "https://forge.example:8443/other/owner//repo.git",
            "https://forge.example:8443/other/../owner/repo.git",
            "https://forge.example:8443/other/%2e%2e/owner/repo.git",
            "https://forge.example:8443//owner/repo.git",
            "https://forge.example:8443/owner/repo.git//",
            "https://forge.example:8443/owner/repo.git?token=fixture",
            "https://fixture@forge.example:8443/owner/repo.git",
            "ssh://git@ssh.example:2222/repos/forge/owner/repo.git",
            "ssh://vcs@ssh.example:22/repos/forge/owner/repo.git",
            "ssh://vcs:fixture@ssh.example:2222/repos/forge/owner/repo.git",
            "ssh://git@ssh.example/other/owner/repo.git",
            "git@ssh.example:/other/owner/repo.git",
        ] {
            assert!(registry.resolve(origin).is_err(), "{origin}");
        }
        let matched = registry
            .resolve("https://forge.example:8443/other-project/repo.git")
            .unwrap()
            .unwrap();
        assert_eq!(
            matched.repo(),
            &RepoPath::parse("other-project/repo").unwrap()
        );
        assert_eq!(
            matched.instance().as_url().as_str(),
            "https://forge.example:8443/"
        );
        assert!(registry
            .resolve("https://forge.example.evil.test/owner/repo.git")
            .unwrap()
            .is_none());
        assert!(registry
            .resolve("git@gitlab.example:team/owner/repo.git")
            .unwrap()
            .is_none());
    }

    #[test]
    fn scp_authority_cannot_contain_a_url_path() {
        let registry = ForgeInstances::parse_config(None, Instance::parse).unwrap();
        assert!(registry
            .resolve("git@codeberg.org/ignored:owner/repo.git")
            .is_err());
    }

    #[test]
    fn codeberg_uses_only_the_fixed_https_instance_and_standard_ssh() {
        let registry = ForgeInstances::parse_config(None, Instance::parse).unwrap();
        for origin in [
            "https://codeberg.org/owner/repo.git",
            "https://CODEBERG.org:443/owner/repo.git",
            "ssh://git@codeberg.org:22/owner/repo.git",
            "git@codeberg.org:owner/repo.git",
        ] {
            let matched = registry.resolve(origin).unwrap().unwrap();
            assert_eq!(matched.kind(), InstanceKind::Codeberg);
            assert_eq!(
                matched.instance().as_url().as_str(),
                "https://codeberg.org/"
            );
        }
        for origin in [
            "http://codeberg.org/owner/repo.git",
            "https://codeberg.org:444/owner/repo.git",
            "ssh://github@codeberg.org/owner/repo.git",
            "git@codeberg.org:/owner/repo.git",
        ] {
            assert!(registry.resolve(origin).is_err(), "{origin}");
        }
    }

    #[test]
    fn invalid_configuration_cannot_claim_codeberg_reuse_origins_or_supply_credentials() {
        let parse = |config: &str| ForgeInstances::parse_config(Some(config), Instance::parse);
        for config in [
            r#"{}"#,
            r#"[{"kind":"codeberg","base_url":"https://mine.example"}]"#,
            r#"[{"kind":"gitea","base_url":"https://codeberg.org:8443/mine"}]"#,
            r#"[{"kind":"forgejo","base_url":"https://mine.example","ssh_base_url":"git@codeberg.org:mine"}]"#,
            r#"[{"kind":"gitea","base_url":"http://127.0.0.1:8443/mine"}]"#,
            r#"[{"kind":"forgejo","base_url":"https://mine.example","token_env":"UNRELATED_TOKEN"}]"#,
            r#"[{"kind":"forgejo","base_url":"https://mine.example","token":"fixture"}]"#,
            r#"[{"kind":"forgejo","base_url":"https://mine.example","ssh_base_url":"ssh://git:fixture@ssh.example/"}]"#,
            r#"[
                {"kind":"forgejo","base_url":"https://mine.example/forge/"},
                {"kind":"gitea","base_url":"https://MINE.example:443/forge"}
            ]"#,
            r#"[
                {"kind":"forgejo","base_url":"https://one.example","ssh_base_url":"ssh://git@git.example/forge"},
                {"kind":"gitea","base_url":"https://two.example","ssh_base_url":"ssh://git@GIT.example:22/forge/"}
            ]"#,
        ] {
            let Err(error) = parse(config) else {
                panic!("accepted invalid fixture configuration: {config}");
            };
            assert!(!format!("{error:?} {error}").contains("fixture"));
            assert!(!format!("{error:?} {error}").contains("UNRELATED_TOKEN"));
        }
    }
}
