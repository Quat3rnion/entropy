use crate::{Client, Error};
use reqwest::Method;
use semver::Version;
use serde::Deserialize;
use serde_json::Value;
use std::cmp::Ordering;

#[derive(Debug, Deserialize)]
pub struct UpdateCheck {
    pub checked_at: Option<String>,
    pub status: UpdateStatus,
    pub release: Option<PublishedRelease>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    Ok,
    Unavailable,
}

#[derive(Debug, Deserialize)]
pub struct PublishedRelease {
    pub version: String,
    pub tag: String,
    pub prerelease: bool,
    pub url: String,
}

impl PublishedRelease {
    /// Compare the published release to the installed version using SemVer precedence.
    pub fn compare_to_installed(&self, installed: &str) -> Option<Ordering> {
        let published = Version::parse(&self.version).ok()?;
        let installed = Version::parse(installed).ok()?;
        Some(published.cmp_precedence(&installed))
    }

    /// Accept only the official GitHub release URL for this tag.
    pub fn canonical_url(&self) -> Option<&str> {
        Version::parse(self.tag.strip_prefix('v').unwrap_or(&self.tag)).ok()?;
        let tag = &self.tag;
        (self.url == format!("https://github.com/Quat3rnion/entropy/releases/tag/{tag}"))
            .then_some(self.url.as_str())
    }
}

impl Client {
    /// Get release information from the controller, which can refresh its cache.
    pub async fn updates(&self) -> Result<UpdateCheck, Error> {
        self.get(&["updates"]).await
    }

    /// Request a release check from the controller.
    pub async fn check_updates(&self) -> Result<UpdateCheck, Error> {
        self.request(Method::POST, &["updates", "check"], None::<&Value>)
            .await?
            .json()
            .await
            .map_err(|_| Error::Wire("expected JSON"))
    }
}
