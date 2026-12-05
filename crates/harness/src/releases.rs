//! A shared, persistent check of Entropy's public release metadata.

use chrono::{DateTime, TimeDelta, Utc};
use reqwest::header::{ACCEPT, LINK};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const RELEASES_PATH: &str = "/repos/Quat3rnion/entropy/releases";
const TAG_URL: &str = "https://github.com/Quat3rnion/entropy/releases/tag/";
const AUTOMATIC_INTERVAL: TimeDelta = TimeDelta::hours(24);
const MANUAL_INTERVAL: TimeDelta = TimeDelta::seconds(60);
const DEADLINE: Duration = Duration::from_secs(5);
const MAX_PAGES: u32 = 10;
const PAGE_SIZE: u32 = 20;
const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_TAG_BYTES: usize = 255;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Ok,
    #[default]
    Unavailable,
}

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Check {
    checked_at: Option<DateTime<Utc>>,
    status: Status,
    release: Option<Release>,
}

#[derive(Deserialize, Serialize)]
struct Release {
    version: String,
    tag: String,
    prerelease: bool,
    url: String,
}

pub(crate) struct Checks {
    url: Option<String>,
    path: PathBuf,
    #[cfg(feature = "test-platform")]
    mock_now: Option<Box<dyn Fn() -> DateTime<Utc> + Send + Sync>>,
    // The API runs each request on its own thread. Share one bounded lookup
    // among simultaneous requests without holding any other controller lock.
    gate: Mutex<()>,
}

impl Checks {
    pub(crate) fn open(dir: &Path, fixture: bool) -> Self {
        Self {
            url: (!fixture).then(|| format!("https://api.github.com{RELEASES_PATH}")),
            path: dir.join("release-check.json"),
            #[cfg(feature = "test-platform")]
            mock_now: None,
            gate: Mutex::new(()),
        }
    }

    #[cfg(feature = "test-platform")]
    pub(crate) fn with_loopback(
        mut self,
        address: std::net::SocketAddr,
        now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Result<Self, String> {
        if !address.ip().is_loopback() {
            return Err("The release fixture address must use loopback.".into());
        }
        self.url = Some(format!("http://{address}{RELEASES_PATH}"));
        self.mock_now = Some(Box::new(now));
        Ok(self)
    }

    pub(crate) fn check(&self, manual: bool) -> Check {
        let Some(url) = &self.url else {
            return Check::default();
        };
        let Ok(_guard) = self.gate.lock() else {
            return Check::default();
        };
        let stored: Check = fs::read(&self.path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        let interval = if manual {
            MANUAL_INTERVAL
        } else {
            AUTOMATIC_INTERVAL
        };
        let now = self.now();
        if stored.checked_at.is_some_and(|at| now - at < interval) {
            return stored;
        }

        // Reserve the attempt even if GitHub is unreachable or the
        // controller restarts before the result comes back.
        let unavailable = Check {
            checked_at: Some(now),
            ..Check::default()
        };
        if self.save(&unavailable).is_err() {
            return Check::default();
        }
        let Ok(release) = fetch(url) else {
            return unavailable;
        };
        let result = Check {
            status: Status::Ok,
            release,
            ..unavailable
        };
        if self.save(&result).is_err() {
            return Check {
                checked_at: Some(now),
                ..Check::default()
            };
        }
        result
    }

    fn now(&self) -> DateTime<Utc> {
        #[cfg(feature = "test-platform")]
        if let Some(now) = &self.mock_now {
            return now();
        }
        Utc::now()
    }

    fn save(&self, result: &Check) -> std::io::Result<()> {
        let dir = self.path.parent().expect("cache has a parent directory");
        let temp = dir.join(format!(".release-check-{}", uuid::Uuid::new_v4()));
        let save = (|| {
            let mut file = File::options().write(true).create_new(true).open(&temp)?;
            serde_json::to_writer(&mut file, result)?;
            file.flush()?;
            file.sync_all()?;
            fs::rename(&temp, &self.path)?;
            File::open(dir)?.sync_all()
        })();
        if save.is_err() {
            let _ = fs::remove_file(temp);
        }
        save
    }
}

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

fn fetch(url: &str) -> Result<Option<Release>, ()> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| ())?;
    let result = runtime.block_on(async {
        tokio::time::timeout(DEADLINE, fetch_pages(url))
            .await
            .map_err(|_| ())?
    });
    // A platform DNS lookup may still be running after the deadline.
    runtime.shutdown_background();
    result
}

async fn fetch_pages(url: &str) -> Result<Option<Release>, ()> {
    let client = reqwest::Client::builder()
        .user_agent("entropy-release-check")
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .map_err(|_| ())?;
    let mut remaining = MAX_BYTES;
    let mut best: Option<(Version, Release)> = None;
    for page in 1..=MAX_PAGES {
        let mut response = client
            .get(url)
            .header(ACCEPT, "application/vnd.github+json")
            .query(&[("per_page", PAGE_SIZE), ("page", page)])
            .send()
            .await
            .map_err(|_| ())?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(());
        }
        // Read the relation, not its URL. Each request uses the pinned
        // endpoint and a controller-generated page number.
        let next = response.headers().get_all(LINK).iter().any(|header| {
            header.to_str().is_ok_and(|links| {
                links.split(',').any(|link| {
                    link.split_once('>').is_some_and(|(_, params)| {
                        params.split(';').any(|p| p.trim() == "rel=\"next\"")
                    })
                })
            })
        });
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| ())? {
            remaining = remaining.checked_sub(chunk.len()).ok_or(())?;
            bytes.extend_from_slice(&chunk);
        }
        let releases: Vec<GitHubRelease> = serde_json::from_slice(&bytes).map_err(|_| ())?;
        for release in releases {
            let tag = release.tag_name;
            if release.draft || tag.len() > MAX_TAG_BYTES {
                continue;
            }
            let version = tag.strip_prefix('v').unwrap_or(&tag);
            let Ok(parsed) = Version::parse(version) else {
                continue;
            };
            if best
                .as_ref()
                .is_none_or(|(current, _)| parsed.cmp_precedence(current).is_gt())
            {
                let selected = Release {
                    version: version.to_owned(),
                    url: format!("{TAG_URL}{tag}"),
                    prerelease: release.prerelease || !parsed.pre.is_empty(),
                    tag,
                };
                best = Some((parsed, selected));
            }
        }
        if !next {
            return Ok(best.map(|(_, release)| release));
        }
    }
    // A partial list cannot establish which release has the highest version.
    Err(())
}
