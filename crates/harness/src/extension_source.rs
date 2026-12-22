//! Pinned remote sources for skill imports.
//!
//! A proposal may name a remote source instead of a reviewed local snapshot:
//! a Git repository at one full commit SHA, or an archive URL serving the
//! complete SKILL.md bound by its sha256. Moving refs are never accepted —
//! the approval binds the source identity, the pinned revision and the
//! reviewed content digest, and the commit re-fetches and fails closed on
//! any change. Fetching runs no code from the source: Git is fetched and
//! checked out without hooks, filters or submodules, and an archive URL is
//! read as bounded raw bytes. Both kinds pass the same destination checks as
//! the other controller web reads, follow no redirect to another host and
//! have a size cap.

use crate::browser_proxy::Destinations;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Read;
use std::path::Path;

/// The reviewed SKILL.md text limit the lifecycle gate enforces; the import
/// read is capped at the same size so a huge file never lands in memory.
const SKILL_LIMIT: usize = 16_384;

/// A pinned remote skill source. Both variants refuse moving refs: the Git
/// variant names one full commit SHA, and the archive variant pins its
/// bytes with a sha256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteSource {
    /// A Git repository at one full commit SHA (40 or 64 lowercase hex).
    Git { url: String, revision: String },
    /// An http or https URL serving the complete SKILL.md, pinned by its
    /// sha256 (64 lowercase hex).
    Archive { url: String, sha256: String },
}

/// Parse one proposal source object strictly: exactly the keys of its kind,
/// a valid URL, and a pinned revision or digest. Anything else — a branch,
/// a tag, `latest`, a short or mixed-case SHA, an extra key — is refused
/// before any fetch happens.
pub(crate) fn parse_remote_source(source: &Value) -> Result<RemoteSource, String> {
    let object = source
        .as_object()
        .ok_or("The import source must be an object.")?;
    let text = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
            .ok_or_else(|| format!("The import source needs a {key}."))
    };
    let exact_keys = |allowed: &[&str]| -> Result<(), String> {
        for key in object.keys() {
            if !allowed.contains(&key.as_str()) {
                return Err(format!("The import source has an unexpected key: {key}."));
            }
        }
        Ok(())
    };
    match object.get("kind").and_then(Value::as_str) {
        Some("git") => {
            exact_keys(&["kind", "url", "revision"])?;
            let url = text("url")?;
            let revision = text("revision")?;
            validate_git_import_url(&url)?;
            if !is_full_sha(&revision) {
                return Err(
                    "Pin the full commit SHA. Branch, tag and other moving refs are refused."
                        .into(),
                );
            }
            Ok(RemoteSource::Git { url, revision })
        }
        Some("archive") => {
            exact_keys(&["kind", "url", "sha256"])?;
            let url = text("url")?;
            let sha256 = text("sha256")?;
            validate_archive_url(&url)?;
            if !is_sha256(&sha256) {
                return Err("The archive source needs a 64-character lowercase hex sha256.".into());
            }
            Ok(RemoteSource::Archive { url, sha256 })
        }
        _ => Err("The import source kind must be git or archive.".into()),
    }
}

/// A full commit SHA: 40 or 64 lowercase hex characters, the only forms a
/// pinned revision may take. Names, short SHAs and mixed case are moving
/// refs and are refused.
pub(crate) fn is_full_sha(revision: &str) -> bool {
    (revision.len() == 40 || revision.len() == 64)
        && revision
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// Validate a Git import URL with the controller's clone-URL rules. The
/// https and ssh forms go through `plugin_package::validate_git_url`
/// unchanged; the plain http form a local or test Git server serves gets
/// the same structural rules the https branch applies.
pub(crate) fn validate_git_import_url(url: &str) -> Result<(), String> {
    if url.len() > 2048 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Invalid Git URL.".into());
    }
    if url.starts_with("http://") {
        let checked =
            crate::browser_proxy::parse_web_url(url).map_err(|_| "Invalid Git URL.".to_string())?;
        if checked.fragment().is_some() || checked.query().is_some() || checked.path() == "/" {
            return Err("A Git URL must name a repository.".into());
        }
        return Ok(());
    }
    crate::plugin_package::validate_git_url(url).map_err(|err| err.to_string())
}

/// Validate an archive URL: http or https without embedded credentials,
/// naming one file (no query, no fragment, not the bare root).
fn validate_archive_url(url: &str) -> Result<(), String> {
    if url.len() > 2048 || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Invalid import URL.".into());
    }
    let checked =
        crate::browser_proxy::parse_web_url(url).map_err(|_| "Invalid import URL.".to_string())?;
    if checked.fragment().is_some() || checked.query().is_some() || checked.path() == "/" {
        return Err("The archive URL must name one file.".into());
    }
    Ok(())
}

/// Fetch one pinned remote source and return the reviewed SKILL.md text.
/// Nothing from the source runs: the Git checkout is fetched and detached
/// onto without hooks, filters or submodules, and the archive bytes are
/// read behind the bounded web-fetch path. An archive must hold exactly the
/// digest the proposal declared.
pub(crate) fn fetch_skill_md(
    source: &RemoteSource,
    work: &Path,
    destinations: Destinations,
) -> Result<String, String> {
    match source {
        RemoteSource::Git { url, revision } => {
            crate::plugin_package::with_egress(destinations, || {
                crate::plugin_package::fetch_pinned(url, revision, work)
            })
            .map_err(fetch_error)?;
            read_skill_md(work)
        }
        RemoteSource::Archive { url, sha256 } => {
            let redirect = |initial: &str, target: &str| same_authority(initial, target);
            let bytes = crate::web_fetch::fetch_bytes(
                url,
                crate::web_fetch::MAX_BYTES,
                destinations,
                Some(&redirect),
            )?;
            let content = String::from_utf8(bytes)
                .map_err(|_| "The imported file is not UTF-8 text.".to_string())?;
            if crate::skills_hub::hash(&content) != *sha256 {
                return Err("The source does not hold the declared digest.".into());
            }
            Ok(content)
        }
    }
}

/// Open the final component without following a symlink or Windows reparse point.
pub(crate) fn open_skill_file(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        let file = options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(std::io::Error::other(
                "Cannot read a skill through a reparse point.",
            ));
        }
        Ok(file)
    }
    #[cfg(not(windows))]
    options.open(path)
}

/// Read one SKILL.md from a checkout root: a regular file, no symlink
/// following, capped at the reviewed size limit.
fn read_skill_md(root: &Path) -> Result<String, String> {
    let file = open_skill_file(&root.join("SKILL.md"))
        .map_err(|_| "The repository has no readable SKILL.md at its root.".to_string())?;
    if !file
        .metadata()
        .map_err(|_| "The imported SKILL.md cannot be read.".to_string())?
        .is_file()
    {
        return Err("The imported SKILL.md is not a regular file.".into());
    }
    let mut body = String::new();
    file.take(SKILL_LIMIT as u64 + 1)
        .read_to_string(&mut body)
        .map_err(|_| "The imported SKILL.md is not valid UTF-8 text.".to_string())?;
    if body.len() > SKILL_LIMIT {
        return Err("The imported SKILL.md exceeds 16 KiB.".into());
    }
    Ok(body)
}

/// Import fetches never redirect to another host: the redirect target must
/// keep the source authority (host and port), so a pinned URL cannot be
/// swapped for a different server mid-flight.
fn same_authority(initial: &str, target: &str) -> Result<(), String> {
    let initial = url::Url::parse(initial).map_err(|_| "invalid redirect origin")?;
    let target = url::Url::parse(target).map_err(|_| "invalid redirect target")?;
    if crate::browser_proxy::authority(&initial) == crate::browser_proxy::authority(&target) {
        Ok(())
    } else {
        Err("The import fetch may not redirect to another host.".into())
    }
}

fn fetch_error(err: crate::plugin_api::PluginError) -> String {
    match err {
        crate::plugin_api::PluginError::Invalid(message) => message,
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sha40() -> String {
        "ab".repeat(20)
    }

    fn sha64() -> String {
        "cd".repeat(32)
    }

    fn git(url: &str, revision: &str) -> Value {
        json!({"kind":"git","url":url,"revision":revision})
    }

    fn archive(url: &str, sha256: &str) -> Value {
        json!({"kind":"archive","url":url,"sha256":sha256})
    }

    #[test]
    fn a_pinned_git_source_parses() {
        // The https and ssh forms go through the existing clone validation.
        assert!(
            parse_remote_source(&git("https://git.example.test/team/skill.git", &sha40())).is_ok()
        );
        assert!(parse_remote_source(&git("git@git.example.test:team/skill.git", &sha40())).is_ok());
        assert!(
            parse_remote_source(&git("ssh://git.example.test/team/skill.git", &sha40())).is_ok()
        );
        // A local or test server may serve plain http with the same rules.
        assert!(parse_remote_source(&git("http://127.0.0.1:8791/repo.git", &sha40())).is_ok());
        // A SHA-256 repository names a 64-character commit.
        assert!(
            parse_remote_source(&git("https://git.example.test/team/skill.git", &sha64())).is_ok()
        );
    }

    #[test]
    fn a_moving_ref_is_refused_not_pinned() {
        for revision in [
            "main",
            "master",
            "v1.0",
            "latest",
            "HEAD",
            "refs/heads/main",
            "origin/main",
            // A short SHA is a prefix, not a pin.
            "abc1234",
            "ab",
            // Mixed case and wrong lengths are not canonical full SHAs.
            "AB".repeat(20).as_str(),
            "a".repeat(39).as_str(),
            "a".repeat(41).as_str(),
            &sha40()[..39],
        ] {
            let error =
                parse_remote_source(&git("https://git.example.test/team/skill.git", revision))
                    .unwrap_err();
            assert!(
                error.contains("moving refs") || error.contains("full commit SHA"),
                "{revision}: {error}"
            );
        }
        // An absent or blank revision is refused too.
        assert!(parse_remote_source(&git("https://git.example.test/team/skill.git", "")).is_err());
    }

    #[test]
    fn an_invalid_git_url_is_refused() {
        for url in [
            "file:///srv/skill.git",
            "ftp://git.example.test/skill.git",
            "git://git.example.test/skill.git",
            "/srv/skill.git",
            // The https branch of the clone validation refuses these.
            "https://git.example.test/",
            "https://git.example.test/skill.git?ref=main",
            "https://git.example.test/skill.git#main",
            "https://user:secret@git.example.test/skill.git",
            "https://git.example.test/skill git.git",
            "",
        ] {
            assert!(parse_remote_source(&git(url, &sha40())).is_err(), "{url}");
        }
        // Sub-delims inside an https path stay inert: the URL reaches Git as
        // one argv element, never through a shell, so the existing clone
        // validation accepts them unchanged.
        assert!(
            parse_remote_source(&git("https://git.example.test/skill.git;rm", &sha40())).is_ok()
        );
    }

    #[test]
    fn an_archive_source_is_digest_bound() {
        assert!(parse_remote_source(&archive(
            "https://git.example.test/team/skill/-/raw/main/SKILL.md",
            &sha64()
        ))
        .is_ok());
        assert!(parse_remote_source(&archive("http://127.0.0.1:8791/SKILL.md", &sha64())).is_ok());
        // The sha256 must be exactly 64 lowercase hex characters.
        for sha in [
            "",
            "not-a-digest",
            &"a".repeat(63),
            &"a".repeat(65),
            &"A".repeat(64),
            &sha40(),
        ] {
            assert!(
                parse_remote_source(&archive("https://git.example.test/SKILL.md", sha)).is_err(),
                "{sha}"
            );
        }
        // Moving endpoints and embedded credentials are not archive URLs.
        for url in [
            "ftp://git.example.test/SKILL.md",
            "https://git.example.test/",
            "https://git.example.test/SKILL.md?token=x",
            "https://git.example.test/SKILL.md#frag",
            "https://user:secret@git.example.test/SKILL.md",
        ] {
            assert!(
                parse_remote_source(&archive(url, &sha64())).is_err(),
                "{url}"
            );
        }
    }

    #[test]
    fn a_malformed_source_object_is_refused() {
        for source in [
            json!({"kind":"git","url":"https://git.example.test/skill.git"}),
            json!({"kind":"git","url":"https://git.example.test/skill.git","revision":sha40(),"path":"SKILL.md"}),
            json!({"kind":"archive","url":"https://git.example.test/SKILL.md"}),
            json!({"kind":"archive","url":"https://git.example.test/SKILL.md","sha256":sha64(),"extra":true}),
            json!({"kind":"local","url":"/srv/skill"}),
            json!({"url":"https://git.example.test/skill.git","revision":sha40()}),
            json!("https://git.example.test/skill.git"),
            json!(null),
        ] {
            assert!(parse_remote_source(&source).is_err(), "{source}");
        }
        // An empty or whitespace value is not a URL or a pin.
        assert!(parse_remote_source(&git("  ", &sha40())).is_err());
        assert!(parse_remote_source(&git("https://git.example.test/skill.git", " ")).is_err());
    }

    #[test]
    fn a_redirect_must_keep_the_source_authority() {
        assert!(same_authority("http://127.0.0.1:8791/a", "http://127.0.0.1:8791/b").is_ok());
        assert!(same_authority("https://git.example.test/a", "https://git.example.test/b").is_ok());
        // A different port is a different host for this rule.
        assert!(same_authority("http://127.0.0.1:8791/a", "http://127.0.0.1:9000/b").is_err());
        assert!(same_authority("http://127.0.0.1:8791/a", "http://localhost:8791/b").is_err());
    }
}
