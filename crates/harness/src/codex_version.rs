//! Resolves the stable `@openai/codex` version used as the discovery
//! `client_version`, from public npm metadata, and caches it locally.
//!
//! The controller asks the Codex backend which models an account may use;
//! the backend judges the request partly by `client_version`. Hardcoding the
//! version in `chat_model.rs` pins it forever, so this module discovers the
//! latest stable release once per day and persists it. Offline it serves the
//! last known version, and with no cache at all it serves `BASELINE`.
//!
//! Discovery safeguards:
//! - One anonymous, separate blocking reqwest client; no redirects, no
//!   credentials, a timeout and a byte bound on the body.
//! - Strict stable semver only: prereleases and build metadata are refused.
//! - Never downgrade: a fetched version below the known version is dropped.
//! - Failed checks record a timestamp so a broken registry does not turn
//!   into a request storm; the daily window covers successes and failures.
//! - The cache is one small JSON file written atomically.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration as StdDuration;

/// Offline and first-start discovery version.
pub(crate) const BASELINE: &str = "0.177.4";

/// Registry document for the `latest` dist-tag of `@openai/codex`.
const REGISTRY_URL: &str = "https://registry.npmjs.org/@openai%2fcodex/latest";

/// A registry response is far below this; a host that exceeds it is refused
/// instead of buffered without bound.
const MAX_BODY_BYTES: usize = 512 * 1024;

/// Largest cache file accepted on read.
const MAX_CACHE_BYTES: usize = 64 * 1024;

/// One refresh per this window, success or failure.
const REFRESH_WINDOW: Duration = Duration::hours(24);

const CACHE_FILE: &str = "codex-version.json";

#[derive(Debug, Serialize, Deserialize)]
struct Cache {
    /// Version to serve. Never lower than the previous value.
    version: String,
    /// Time of the last refresh attempt, successful or not. Gates the daily
    /// window so a failing registry does not trigger a request storm.
    checked_at: DateTime<Utc>,
}

/// The version to use right now, without any network access: the last
/// cached value, or `BASELINE` when nothing is cached or the cache is
/// unreadable.
pub(crate) fn cached(dir: &Path) -> String {
    read_cache(dir)
        .map(|c| c.version)
        .unwrap_or_else(|| BASELINE.to_string())
}

/// Resolve the discovery version now. Returns immediately from the cache when
/// the last attempt (success or failure) is inside the daily window. On a
/// fresh attempt it fetches the registry, refuses anything that is not strict
/// stable semver or lower than the known version, and persists the outcome
/// atomically. Never fails and never returns below `BASELINE`.
pub(crate) fn refresh(dir: &Path) -> String {
    refresh_with(dir, &fetch_latest_from_registry, Utc::now())
}

/// Testable core: injected fetch and clock.
fn refresh_with(
    dir: &Path,
    fetch: &dyn Fn() -> Result<String, String>,
    now: DateTime<Utc>,
) -> String {
    let existing = read_cache(dir);
    if let Some(cache) = &existing {
        if cache.checked_at <= now && now - cache.checked_at < REFRESH_WINDOW {
            return cache.version.clone();
        }
    }
    #[derive(Deserialize)]
    struct Package {
        name: String,
        version: String,
    }
    let floor = existing
        .and_then(|c| parse_stable(&c.version))
        .unwrap_or_else(|| semver::Version::parse(BASELINE).expect("valid baseline"));
    let version = fetch()
        .ok()
        .and_then(|body| serde_json::from_str::<Package>(&body).ok())
        .filter(|p| p.name == "@openai/codex")
        .and_then(|p| parse_stable(&p.version))
        .filter(|v| v >= &floor)
        .unwrap_or(floor)
        .to_string();
    let cache = Cache {
        version,
        checked_at: now,
    };
    if write_cache(dir, &cache).is_err() {
        eprintln!("Could not persist the Codex discovery version.");
    }
    cache.version
}

fn write_cache(dir: &Path, cache: &Cache) -> std::io::Result<()> {
    let tmp = dir.join(format!("{CACHE_FILE}.{}", uuid::Uuid::new_v4()));
    let mut file = std::fs::File::create_new(&tmp)?;
    let result = serde_json::to_writer(&mut file, cache).map_err(std::io::Error::other);
    drop(file);
    result
        .and_then(|_| std::fs::rename(&tmp, dir.join(CACHE_FILE)))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(tmp);
        })
}

fn read_cache(dir: &Path) -> Option<Cache> {
    let path = dir.join(CACHE_FILE);
    let mut body = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(MAX_CACHE_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .ok()?;
    if body.len() > MAX_CACHE_BYTES {
        return None;
    }
    let cache: Cache = serde_json::from_slice(&body).ok()?;
    (parse_stable(&cache.version)? >= parse_stable(BASELINE)?).then_some(cache)
}

/// Strict stable semver: no prerelease, no build metadata.
fn parse_stable(text: &str) -> Option<semver::Version> {
    let version = semver::Version::parse(text).ok()?;
    if version.pre.is_empty() && version.build.is_empty() {
        Some(version)
    } else {
        None
    }
}

fn fetch_latest_from_registry() -> Result<String, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(StdDuration::from_secs(15))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent("entropy-harness codex-version")
        .build()
        .map_err(|e| format!("client build failed: {e}"))?;
    let mut response = client
        .get(REGISTRY_URL)
        .send()
        .map_err(|e| format!("registry request failed: {e}"))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("{REGISTRY_URL} returned HTTP {status}"));
    }
    let mut buf = Vec::new();
    if let Err(e) = response.copy_to(&mut TakeBounded(&mut buf, MAX_BODY_BYTES)) {
        return Err(format!("registry body read failed: {e}"));
    }
    String::from_utf8(buf).map_err(|e| format!("registry body not utf-8: {e}"))
}

/// Reader that refuses to buffer past a fixed limit.
struct TakeBounded<'a>(&'a mut Vec<u8>, usize);

impl Write for TakeBounded<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.0.len() + buf.len() > self.1 {
            return Err(std::io::Error::other("response limit exceeded"));
        }
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = crate::controller::Controller::scratch(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ok(body: &str) -> Result<String, String> {
        Ok(body.to_string())
    }
    fn err() -> Result<String, String> {
        Err("offline".to_string())
    }
    fn doc(version: &str) -> String {
        format!("{{\"name\":\"@openai/codex\",\"version\":\"{version}\"}}")
    }

    #[test]
    fn reject_invalid_version_in_valid_cache() {
        let dir = scratch("bad-codex-cache");
        for version in ["0.1.0", "1.0.0+build", "1.0.0&extra=1"] {
            std::fs::write(
                dir.join(CACHE_FILE),
                serde_json::json!({"version":version,"checked_at":Utc::now()}).to_string(),
            )
            .unwrap();
            assert_eq!(cached(&dir), BASELINE);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn refresh_caches_fresh_stable_version() {
        let dir = scratch("fresh");
        let fetch = || ok(&doc("0.178.0"));
        let now = DateTime::parse_from_rfc3339("2026-12-14T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let got = refresh_with(&dir, &fetch, now);
        assert_eq!(got, "0.178.0");
        assert_eq!(cached(&dir), "0.178.0");
        // Inside the daily window the cache is served without a fetch.
        let calls = std::cell::Cell::new(0);
        let counting = || {
            calls.set(calls.get() + 1);
            ok(&doc("0.179.0"))
        };
        let later = now + Duration::hours(1);
        let got = refresh_with(&dir, &counting, later);
        assert_eq!(got, "0.178.0");
        assert_eq!(calls.get(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prerelease_is_refused_and_baseline_kept() {
        let dir = scratch("prerelease");
        let fetch = || ok(&doc("0.179.0-rc.1"));
        let now = Utc::now();
        let got = refresh_with(&dir, &fetch, now);
        assert_eq!(got, BASELINE);
        assert_eq!(cached(&dir), BASELINE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn never_downgrades() {
        let dir = scratch("downgrade");
        let fetch = || ok(&doc("0.170.0"));
        let got = refresh_with(&dir, &fetch, Utc::now());
        assert_eq!(got, BASELINE);
        // A newer version first, then an older one after the window: keep new.
        let fetch2 = || ok(&doc("0.180.0"));
        let got = refresh_with(&dir, &fetch2, Utc::now() + Duration::hours(25));
        assert_eq!(got, "0.180.0");
        let fetch3 = || ok(&doc("0.179.0"));
        let got = refresh_with(&dir, &fetch3, Utc::now() + Duration::hours(49));
        assert_eq!(got, "0.180.0");
        assert_eq!(cached(&dir), "0.180.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failure_records_attempt_and_serves_last_known() {
        let dir = scratch("failure");
        let fetch = || ok(&doc("0.181.0"));
        let got = refresh_with(&dir, &fetch, Utc::now());
        assert_eq!(got, "0.181.0");
        let calls = std::cell::Cell::new(0);
        let failing = || {
            calls.set(calls.get() + 1);
            err()
        };
        // Failure outside the window keeps the last known version and records
        // the attempt so the registry is not hit in a storm.
        let later = Utc::now() + Duration::hours(25);
        let got = refresh_with(&dir, &failing, later);
        assert_eq!(got, "0.181.0");
        assert_eq!(calls.get(), 1);
        // A second failure inside the window does not fetch again.
        let got = refresh_with(&dir, &failing, later + Duration::minutes(5));
        assert_eq!(got, "0.181.0");
        assert_eq!(calls.get(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_first_run_serves_baseline() {
        let dir = scratch("offline-first");
        let got = refresh_with(&dir, &err, Utc::now());
        assert_eq!(got, BASELINE);
        assert_eq!(cached(&dir), BASELINE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cached_without_cache_serves_baseline() {
        let dir = scratch("no-cache");
        assert_eq!(cached(&dir), BASELINE);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn garbage_cache_falls_back_to_baseline() {
        let dir = scratch("garbage");
        std::fs::write(dir.join(CACHE_FILE), b"not json").unwrap();
        assert_eq!(cached(&dir), BASELINE);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
