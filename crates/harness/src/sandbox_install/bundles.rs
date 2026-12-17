//! Resolves the bundles a sandbox install may stage, for the operator preview.
//!
//! Two bundle sources exist, and both are resolved locally: no network, no
//! package registries.
//!
//! * `source = "playwright"`, `name = "chromium-headless-shell"`,
//!   `version = <revision>`: the actual missing Chromium for the pinned
//!   Entropy Playwright browser (playwright-core 1.58.2 in `web/package.json`).
//!   The only trusted verification input is `web/node_modules/playwright-core/
//!   browsers.json` (`inputs`); the resolver checks that its `chromium-headless-shell`
//!   entry still pins revision 1208 / browserVersion 145.0.7632.6 and fails
//!   closed otherwise. The download is the fixed official Chrome for Testing
//!   HTTPS host and path, never a URL taken from an input file.
//! * Any other `source` names a trusted local operator catalog: a project-specific
//!   manifest of SHA256-pinned archives stored in controller state outside the
//!   workspace:
//!
//!   ```text
//!   {state}/bundles/{project}/catalogs/{catalog}.json
//!   {state}/bundles/{project}/archives/{catalog}/{archive}
//!   ```
//!
//!   ```json
//!   {"catalog": "<catalog name>",
//!    "entries": {"<name>": {"<version>": {
//!      "archive": "<filename>", "sha256": "<64 lowercase hex>",
//!      "size": 123, "root": "<optional sole top-level entry>"}}}}
//!   ```
//!
//! `resolve` is called before proposing a bundle and again immediately before
//! executing it; the caller compares both results and refuses on any difference.
//! The returned JSON is safe to show (no host paths) and carries the SHA256 pin
//! for catalog bundles, the official browser version for Playwright bundles.
//! The pins here are duplicated in `bundles.py`, which re-derives the same
//! resolution after approval; change both together.

use std::path::Path;

use serde_json::{json, Value};

// Resolved bundles are staged by `bundles.py` next to this module, which the
// controller wrapper embeds with `include_str!` and launches as
// `/usr/bin/python3 -I -c SOURCE ...` after approval (fresh private empty
// cwd, cleared environment, capped time). The pins below are duplicated in
// that script; change both together.

const PLAYWRIGHT_SOURCE: &str = "playwright";
const PLAYWRIGHT_NAME: &str = "chromium-headless-shell";
/// Mirrors `web/node_modules/playwright-core/browsers.json` for the pinned
/// playwright-core 1.58.2. Kept in sync with `bundles.py`.
const PLAYWRIGHT_REVISION: &str = "1208";
const PLAYWRIGHT_BROWSER_VERSION: &str = "145.0.7632.6";
/// Fixed official Chrome for Testing host and path; nothing else may supply a URL.
const CFT_URL: &str = "https://storage.googleapis.com/chrome-for-testing-public/145.0.7632.6/linux64/chrome-headless-shell-linux64.zip";
const ZIP_ARCHIVE: &str = "chrome-headless-shell-linux64.zip";

const MAX_JSON_BYTES: u64 = 1024 * 1024;
/// Applied when a catalog entry does not pin an exact archive size.
const DEFAULT_ARCHIVE_LIMIT: u64 = 512 * 1024 * 1024;
const MAX_IDENT_LEN: usize = 128;

/// Resolve one bundle for the operator preview. Never touches the network and
/// never writes; the archive is verified byte-for-byte by the helper after
/// approval. `inputs` is the trusted `browsers.json` path for Playwright
/// bundles and is unused for catalogs.
pub(super) fn resolve(
    state: &Path,
    project: &str,
    inputs: Option<&Path>,
    source: &str,
    name: &str,
    version: &str,
) -> Result<Value, String> {
    check_ident(project, "project")?;
    check_ident(source, "source")?;
    check_ident(name, "name")?;
    check_ident(version, "version")?;
    if source == PLAYWRIGHT_SOURCE {
        resolve_playwright(inputs, name, version)
    } else {
        resolve_catalog(state, project, source, name, version)
    }
}

/// Identifiers become path segments, so they are restricted to a safe charset
/// (the same rule `bundles.py` enforces).
fn check_ident(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > MAX_IDENT_LEN
        || value == "."
        || value == ".."
        || !value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
    {
        return Err(format!(
            "invalid {label}: expected 1-128 chars of A-Z a-z 0-9 . _ + -"
        ));
    }
    Ok(())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
}

fn read_limited_json(path: &Path, label: &str) -> Result<Value, String> {
    let meta = std::fs::metadata(path).map_err(|_| format!("{label} is missing"))?;
    if !meta.is_file() {
        return Err(format!("{label} is not a regular file"));
    }
    if meta.len() > MAX_JSON_BYTES {
        return Err(format!("{label} exceeds {MAX_JSON_BYTES} bytes"));
    }
    let text = std::fs::read_to_string(path).map_err(|_| format!("{label} is not valid UTF-8"))?;
    serde_json::from_str(&text).map_err(|_| format!("{label} is not valid JSON"))
}

fn resolve_catalog(
    state: &Path,
    project: &str,
    catalog: &str,
    name: &str,
    version: &str,
) -> Result<Value, String> {
    let manifest_path = state
        .join("bundles")
        .join(project)
        .join("catalogs")
        .join(format!("{catalog}.json"));
    let manifest = read_limited_json(&manifest_path, "catalog manifest")?;
    if manifest.get("catalog").and_then(Value::as_str) != Some(catalog) {
        return Err("catalog manifest does not match the requested catalog".to_string());
    }
    let entries = manifest
        .get("entries")
        .and_then(Value::as_object)
        .ok_or("catalog manifest has no entries object")?;
    let by_name = entries
        .get(name)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("catalog {catalog} has no bundle {name}"))?;
    let entry = by_name
        .get(version)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("catalog {catalog} has no {name} {version}"))?;
    let archive = entry
        .get("archive")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("catalog entry {name} {version} has no archive pin"))?;
    check_ident(archive, "archive")?;
    let sha = entry
        .get("sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("catalog entry {name} {version} has no sha256 pin"))?;
    if !is_sha256(sha) {
        return Err(format!(
            "catalog entry {name} {version} has an invalid sha256 pin"
        ));
    }
    let mut out = json!({
        "kind": "catalog",
        "source": catalog,
        "name": name,
        "version": version,
        "sha256": sha,
        "archive": archive,
    });
    if let Some(size) = entry.get("size").filter(|value| !value.is_null()) {
        let size = size
            .as_u64()
            .ok_or_else(|| format!("catalog entry {name} {version} has an invalid size pin"))?;
        out["size"] = json!(size);
    }
    if let Some(root) = entry.get("root").filter(|value| !value.is_null()) {
        let root = root
            .as_str()
            .ok_or_else(|| format!("catalog entry {name} {version} has an invalid root pin"))?;
        check_ident(root, "root")?;
        out["root"] = json!(root);
    }
    let archive_path = state
        .join("bundles")
        .join(project)
        .join("archives")
        .join(catalog)
        .join(archive);
    let meta =
        std::fs::metadata(&archive_path).map_err(|_| "catalog archive is missing".to_string())?;
    if !meta.is_file() {
        return Err("catalog archive is not a regular file".to_string());
    }
    if let Some(size) = out.get("size").and_then(Value::as_u64) {
        if meta.len() != size {
            return Err("catalog archive size does not match the catalog pin".to_string());
        }
    }
    if meta.len() > DEFAULT_ARCHIVE_LIMIT {
        return Err("catalog archive exceeds the size limit".to_string());
    }
    Ok(out)
}

fn resolve_playwright(inputs: Option<&Path>, name: &str, version: &str) -> Result<Value, String> {
    if name != PLAYWRIGHT_NAME {
        return Err(format!(
            "unsupported playwright bundle {name:?}; only {PLAYWRIGHT_NAME} is supported"
        ));
    }
    if version != PLAYWRIGHT_REVISION {
        return Err(format!(
            "unsupported {PLAYWRIGHT_NAME} revision {version:?}; only {PLAYWRIGHT_REVISION} is supported"
        ));
    }
    let inputs = inputs.ok_or("playwright bundle requires the trusted browsers.json input")?;
    let doc = read_limited_json(inputs, "trusted browsers.json")?;
    let browsers = doc
        .get("browsers")
        .and_then(Value::as_array)
        .ok_or("trusted browsers.json has no browsers list")?;
    let found = browsers
        .iter()
        .find(|browser| browser.get("name").and_then(Value::as_str) == Some(PLAYWRIGHT_NAME))
        .ok_or(format!(
            "trusted browsers.json has no {PLAYWRIGHT_NAME} entry"
        ))?;
    let revision = found
        .get("revision")
        .and_then(Value::as_str)
        .ok_or(format!(
            "trusted browsers.json {PLAYWRIGHT_NAME} has no revision"
        ))?;
    if revision != PLAYWRIGHT_REVISION {
        return Err(format!(
            "trusted browsers.json revision {revision} does not match the pinned {PLAYWRIGHT_REVISION}"
        ));
    }
    let browser_version = found
        .get("browserVersion")
        .and_then(Value::as_str)
        .ok_or(format!(
            "trusted browsers.json {PLAYWRIGHT_NAME} has no browserVersion"
        ))?;
    if browser_version != PLAYWRIGHT_BROWSER_VERSION {
        return Err(format!(
            "trusted browsers.json browserVersion {browser_version} does not match the pinned {PLAYWRIGHT_BROWSER_VERSION}"
        ));
    }
    Ok(json!({
        "kind": "playwright",
        "source": PLAYWRIGHT_SOURCE,
        "name": PLAYWRIGHT_NAME,
        "version": PLAYWRIGHT_REVISION,
        "browserVersion": PLAYWRIGHT_BROWSER_VERSION,
        "url": CFT_URL,
        "archive": ZIP_ARCHIVE,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_state(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "entropy-bundles-{}-{}-{}",
            label,
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_catalog(state: &Path, project: &str, catalog: &str, manifest: Value) {
        let dir = state.join("bundles").join(project).join("catalogs");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(format!("{catalog}.json")), manifest.to_string()).unwrap();
    }

    fn write_archive(state: &Path, project: &str, catalog: &str, archive: &str, bytes: &[u8]) {
        let dir = state
            .join("bundles")
            .join(project)
            .join("archives")
            .join(catalog);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(archive), bytes).unwrap();
    }

    fn browsers_json(revision: &str, browser_version: &str) -> Value {
        json!({"browsers": [{
            "name": "chromium-headless-shell",
            "revision": revision,
            "browserVersion": browser_version,
        }]})
    }

    const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn catalog_resolve_returns_the_pinned_preview() {
        let state = temp_state("catalog-ok");
        write_catalog(
            &state,
            "proj",
            "acme",
            json!({
                "catalog": "acme",
                "entries": {"tool": {"1.0.0": {
                    "archive": "tool-1.0.0.tar.gz",
                    "sha256": SHA,
                    "size": 5,
                    "root": "tool-1.0.0",
                }}},
            }),
        );
        write_archive(&state, "proj", "acme", "tool-1.0.0.tar.gz", b"hello");
        let resolved = resolve(&state, "proj", None, "acme", "tool", "1.0.0").unwrap();
        assert_eq!(resolved["kind"], "catalog");
        assert_eq!(resolved["source"], "acme");
        assert_eq!(resolved["name"], "tool");
        assert_eq!(resolved["version"], "1.0.0");
        assert_eq!(resolved["sha256"], SHA);
        assert_eq!(resolved["archive"], "tool-1.0.0.tar.gz");
        assert_eq!(resolved["size"], 5);
        assert_eq!(resolved["root"], "tool-1.0.0");
        // The preview carries no host paths.
        let rendered = resolved.to_string();
        assert!(!rendered.contains(&state.to_string_lossy().to_string()));
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn catalog_resolve_fails_closed_on_bad_pins() {
        let state = temp_state("catalog-bad");
        let base = json!({
            "catalog": "acme",
            "entries": {"tool": {"1.0.0": {
                "archive": "tool.tar.gz",
                "sha256": SHA,
            }}},
        });
        write_catalog(&state, "proj", "acme", base);
        write_archive(&state, "proj", "acme", "tool.tar.gz", b"hello");
        assert!(resolve(&state, "proj", None, "acme", "tool", "2.0.0").is_err());

        let bad_sha = json!({
            "catalog": "acme",
            "entries": {"tool": {"1.0.0": {
                "archive": "tool.tar.gz",
                "sha256": "not-a-sha",
            }}},
        });
        write_catalog(&state, "proj", "acme", bad_sha);
        assert!(resolve(&state, "proj", None, "acme", "tool", "1.0.0").is_err());

        let missing_archive = json!({
            "catalog": "acme",
            "entries": {"tool": {"1.0.0": {
                "archive": "absent.tar.gz",
                "sha256": SHA,
            }}},
        });
        write_catalog(&state, "proj", "acme", missing_archive);
        assert!(resolve(&state, "proj", None, "acme", "tool", "1.0.0").is_err());

        let wrong_size = json!({
            "catalog": "acme",
            "entries": {"tool": {"1.0.0": {
                "archive": "tool.tar.gz",
                "sha256": SHA,
                "size": 999,
            }}},
        });
        write_catalog(&state, "proj", "acme", wrong_size);
        assert!(resolve(&state, "proj", None, "acme", "tool", "1.0.0").is_err());
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn catalog_resolve_rejects_unsafe_identifiers() {
        let state = temp_state("catalog-ident");
        for project in ["../escape", "with space", "", "a/b"] {
            assert!(resolve(&state, project, None, "acme", "tool", "1.0.0").is_err());
        }
        assert!(resolve(&state, "proj", None, "../catalog", "tool", "1.0.0").is_err());
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn playwright_resolve_requires_and_checks_trusted_inputs() {
        let state = temp_state("playwright");
        // No trusted input: fail closed.
        assert!(resolve(
            &state,
            "proj",
            None,
            "playwright",
            "chromium-headless-shell",
            "1208"
        )
        .is_err());
        let inputs = state.join("browsers.json");
        fs::write(&inputs, browsers_json("1208", "145.0.7632.6").to_string()).unwrap();
        let resolved = resolve(
            &state,
            "proj",
            Some(inputs.as_path()),
            "playwright",
            "chromium-headless-shell",
            "1208",
        )
        .unwrap();
        assert_eq!(resolved["kind"], "playwright");
        assert_eq!(resolved["browserVersion"], "145.0.7632.6");
        assert_eq!(
            resolved["url"],
            "https://storage.googleapis.com/chrome-for-testing-public/145.0.7632.6/linux64/chrome-headless-shell-linux64.zip"
        );
        // Drifted trusted input: fail closed.
        fs::write(&inputs, browsers_json("1209", "145.0.7632.6").to_string()).unwrap();
        assert!(resolve(
            &state,
            "proj",
            Some(inputs.as_path()),
            "playwright",
            "chromium-headless-shell",
            "1208"
        )
        .is_err());
        fs::write(&inputs, browsers_json("1208", "146.0.0.0").to_string()).unwrap();
        assert!(resolve(
            &state,
            "proj",
            Some(inputs.as_path()),
            "playwright",
            "chromium-headless-shell",
            "1208"
        )
        .is_err());
        fs::remove_dir_all(&state).unwrap();
    }

    #[test]
    fn playwright_resolve_rejects_unpinned_requests() {
        let state = temp_state("playwright-unpinned");
        let inputs = state.join("browsers.json");
        fs::write(&inputs, browsers_json("1208", "145.0.7632.6").to_string()).unwrap();
        assert!(resolve(
            &state,
            "proj",
            Some(inputs.as_path()),
            "playwright",
            "chromium",
            "1208"
        )
        .is_err());
        assert!(resolve(
            &state,
            "proj",
            Some(inputs.as_path()),
            "playwright",
            "chromium-headless-shell",
            "9999"
        )
        .is_err());
        fs::remove_dir_all(&state).unwrap();
    }
}
