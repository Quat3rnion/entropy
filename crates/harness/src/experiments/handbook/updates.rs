//! Handbook refresh: pull one validated update version from an approved
//! local mirror or HTTPS source into a content-addressed store under `root`.
//!
//! Trust model (all sources and keys are pinned by the owner's policy; the
//! controller only ever holds public keys, never a signing secret):
//!
//! Policy fields:
//! - `source`: the one place an update may come from.
//!   `{"kind":"local","path":"/abs/mirror"}` reads `manifest.json` and the
//!   package files from a mirrored directory; `{"kind":"https","url":"https://..."}`
//!   fetches the manifest URL through the bounded `web_fetch` path (same-origin
//!   redirects only, the pinned authority is the only destination).
//! - `publishers`: the allowed publisher keys, `[{"id":..,"key":..}]`. Each
//!   key is a 32-byte ED25519 public key in standard base64 (padding
//!   optional); ids must be unique. The publisher signs with the matching
//!   private key, which never reaches this controller.
//! - `sdk`: REQUIRED semver requirement the update's `sdk` must satisfy.
//! - `target`: REQUIRED GPU target id the update may serve.
//!
//! Manifest file (fetched from `source`):
//! ```json
//! {"payload": {"version": "2026.12.17-1", "sdk": "0.4.2", "target": "gfx1151",
//!   "documents": [{"target":..,"kind":..,"title":..,"body":..,"source":..,"revision":..}],
//!   "tools": [{"name":..,"version":..,"files":[{"name":..,"sha256":..,"bytes":..}]}]},
//!  "publisher": "amdgpu-notes", "signature": "base64 64-byte ED25519 signature"}
//! ```
//! `publisher` and `signature` appear together or not at all. The signature
//! covers the canonical JSON encoding of the payload (object keys sorted, no
//! whitespace), so it binds content, not file formatting. A signed update
//! activates automatically only when the publisher is allowed and the
//! signature verifies; an invalid signature is rejected even when an
//! `approved_digest` is supplied. An unsigned update needs `approved_digest`,
//! the exact SHA-256 (64 lowercase hex) of the manifest file bytes; a supplied
//! digest is always bound to those exact bytes and never bypasses a
//! signature. `sdk` must be valid semver and satisfy the policy pin, `target`
//! must match the policy pin, every document must carry the pack target, and
//! kinds stay within the handbook's `vendor|measured|procedure` set.
//!
//! Storage under `root` (the parent's active snapshot is never touched; the
//! parent owns scheduling, atomic activation and rollback of snapshots):
//! - `blobs/<2 hex>/<sha256>`: content-addressed package files, written only
//!   after the fetched bytes match the declared size and digest; existing
//!   blobs are re-verified on every refresh.
//! - `versions/<version>/manifest.json`: the retained manifest bytes. A
//!   version label is immutable: identical bytes are an idempotent no-op,
//!   different bytes are a conflict.
//!
//! A failed refresh is non-destructive: it leaves retained blobs and version
//! records in place because a concurrent refresh may already rely on them;
//! only the failing call's own uncommitted temp files are removed.

use base64::{
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
    Engine,
};
use ring::signature::{UnparsedPublicKey, ED25519};
use semver::{Version, VersionReq};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use url::Url;

use crate::browser_proxy::{authority, parse_web_url, Destinations};
use crate::web_fetch;

const MANIFEST_FILE: &str = "manifest.json";
const MANIFEST_MAX_BYTES: usize = 1024 * 1024;
const TOOL_FILE_MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_PATH: usize = 4096;
const MAX_NAME: usize = 512;
const MAX_ID: usize = 64;
const MAX_TARGET: usize = 32;
/// ED25519 public key length, per RFC 8032.
const PUBLIC_KEY_LEN: usize = 32;
/// ED25519 signature length, per RFC 8032.
const SIGNATURE_LEN: usize = 64;
const TITLE_MAX: usize = 300;
const SOURCE_MAX: usize = 300;
const REVISION_MAX: usize = 128;
const TOOL_VERSION_MAX: usize = 64;

/// Where one update may come from. Only these two shapes exist; a policy can
/// never smuggle a second source or a bare path into a refresh.
enum Source {
    Local { dir: PathBuf },
    Https { base: Url },
}

struct LoadedPolicy {
    source: Source,
    publishers: BTreeMap<String, Vec<u8>>,
    sdk: VersionReq,
    target: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredPolicy {
    source: SourcePolicy,
    #[serde(default)]
    publishers: Vec<PublisherPolicy>,
    sdk: String,
    target: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SourcePolicy {
    kind: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublisherPolicy {
    id: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    payload: Payload,
    #[serde(default)]
    publisher: Option<String>,
    #[serde(default)]
    signature: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload {
    version: String,
    sdk: String,
    target: String,
    #[serde(default)]
    documents: Vec<Document>,
    #[serde(default)]
    tools: Vec<Tool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    target: String,
    kind: String,
    title: String,
    body: String,
    source: String,
    revision: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tool {
    name: String,
    version: String,
    files: Vec<ToolFile>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ToolFile {
    name: String,
    sha256: String,
    bytes: u64,
}

/// Lowercase SHA-256 hex of bytes, as every other digest in this store.
fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from_digit(u32::from(byte >> 4), 16).expect("nibble"));
        out.push(char::from_digit(u32::from(byte & 0x0f), 16).expect("nibble"));
    }
    out
}

/// Standard base64, with or without padding. Both spellings are unambiguous
/// in practice: padded input only decodes with the standard engine and
/// unpadded input only with the unpadded one, except exact multiples of three
/// bytes, which decode identically under both.
fn decode_base64(text: &str, what: &str) -> Result<Vec<u8>, String> {
    STANDARD
        .decode(text)
        .or_else(|_| STANDARD_NO_PAD.decode(text))
        .map_err(|_| format!("{what} is not standard base64"))
}

/// True when `signature` is a 64-byte base64 ED25519 signature of `message`
/// under the 32-byte `public_key`. A malformed signature is invalid, never
/// ignored.
fn signature_valid(public_key: &[u8], message: &[u8], signature: &str) -> bool {
    if public_key.len() != PUBLIC_KEY_LEN {
        return false;
    }
    let Ok(sig) = decode_base64(signature, "publisher signature") else {
        return false;
    };
    if sig.len() != SIGNATURE_LEN {
        return false;
    }
    UnparsedPublicKey::new(&ED25519, public_key)
        .verify(message, &sig)
        .is_ok()
}

/// Canonical bytes of a payload value: object keys sorted, no whitespace.
/// Mirrors `fleet::artifacts::canonical`, which is Linux-only; the publisher
/// signs exactly these bytes so a signature never depends on file formatting.
fn canonical(value: &Value) -> Result<Vec<u8>, String> {
    fn write(out: &mut Vec<u8>, value: &Value) -> Result<(), String> {
        match value {
            Value::Null => out.extend_from_slice(b"null"),
            Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
            Value::Number(n) => out.extend_from_slice(n.to_string().as_bytes()),
            Value::String(s) => {
                let text = serde_json::to_string(s).map_err(|e| e.to_string())?;
                out.extend_from_slice(text.as_bytes());
            }
            Value::Array(items) => {
                out.push(b'[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(b',');
                    }
                    write(out, item)?;
                }
                out.push(b']');
            }
            Value::Object(map) => {
                let mut entries: Vec<(&String, &Value)> = map.iter().collect();
                entries.sort_by(|a, b| a.0.cmp(b.0));
                out.push(b'{');
                for (index, (key, value)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push(b',');
                    }
                    let text = serde_json::to_string(*key).map_err(|e| e.to_string())?;
                    out.extend_from_slice(text.as_bytes());
                    out.push(b':');
                    write(out, value)?;
                }
                out.push(b'}');
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    write(&mut out, value)?;
    Ok(out)
}

fn valid_id(text: &str, max: usize) -> bool {
    !text.is_empty()
        && text.len() <= max
        && text != "."
        && text != ".."
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn valid_target(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_TARGET
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn valid_hex64(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// A mirror-relative file name: no absolute path, no `.`/`..` component, no
/// empty component and no control character, so it can never escape the mirror.
fn valid_rel_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.contains(['\\', ':', '#', '?', '%'])
        && name.split('/').all(|part| {
            !part.is_empty() && part != "." && part != ".." && !part.chars().any(|c| c.is_control())
        })
}

fn line_field(text: &str, max: usize, what: &str) -> Result<(), String> {
    if text.is_empty() || text.len() > max || text.chars().any(|c| c.is_control()) {
        return Err(format!(
            "{what} must be at most {max} bytes without control characters"
        ));
    }
    Ok(())
}

fn body_field(text: &str, what: &str) -> Result<(), String> {
    if text.is_empty()
        || text
            .chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    {
        return Err(format!("{what} must be non-empty text"));
    }
    Ok(())
}

fn parse_policy(policy: &Value) -> Result<LoadedPolicy, String> {
    let stored: StoredPolicy = serde_json::from_value(policy.clone())
        .map_err(|e| format!("handbook policy is invalid: {e}"))?;
    let source = match stored.source.kind.as_str() {
        "local" => {
            let path = stored
                .source
                .path
                .as_deref()
                .filter(|p| !p.is_empty())
                .ok_or("handbook source path is required for a local mirror")?;
            if stored.source.url.is_some() {
                return Err("a local mirror source takes path, not url".into());
            }
            if path.len() > MAX_PATH
                || path.chars().any(|c| c.is_control())
                || !Path::new(path).is_absolute()
            {
                return Err("handbook source path must be an absolute path".into());
            }
            Source::Local {
                dir: PathBuf::from(path),
            }
        }
        "https" => {
            let raw = stored
                .source
                .url
                .as_deref()
                .filter(|u| !u.is_empty())
                .ok_or("handbook source url is required for an https source")?;
            if stored.source.path.is_some() {
                return Err("an https source takes url, not path".into());
            }
            let url = parse_web_url(raw)?;
            if url.scheme() != "https" {
                return Err("handbook https source must use the https scheme".into());
            }
            Source::Https { base: url }
        }
        other => {
            return Err(format!(
                "handbook source kind {other} must be local or https"
            ))
        }
    };
    if stored.publishers.is_empty() {
        return Err("handbook policy allows no publisher keys".into());
    }
    let mut publishers = BTreeMap::new();
    for publisher in &stored.publishers {
        if !valid_id(&publisher.id, MAX_ID) {
            return Err(format!("publisher id {} is invalid", publisher.id));
        }
        let key = decode_base64(&publisher.key, "publisher key")?;
        if key.len() != PUBLIC_KEY_LEN {
            return Err(format!(
                "publisher key {} must decode to {PUBLIC_KEY_LEN} bytes (an ED25519 public key)",
                publisher.id
            ));
        }
        if publishers.insert(publisher.id.clone(), key).is_some() {
            return Err(format!("publisher id {} appears twice", publisher.id));
        }
    }
    let sdk = VersionReq::parse(&stored.sdk).map_err(|_| {
        format!(
            "handbook policy sdk pin {} is not a semver requirement",
            stored.sdk
        )
    })?;
    if !valid_target(&stored.target) {
        return Err(format!(
            "handbook policy target pin {} is invalid",
            stored.target
        ));
    }
    Ok(LoadedPolicy {
        source,
        publishers,
        sdk,
        target: stored.target,
    })
}

/// Validate a handbook policy without fetching anything: the source must be
/// one pinned local mirror or https URL, publisher keys must be well-formed
/// 32-byte ED25519 public keys, and both the `sdk` and `target` pins are
/// required on every policy.
pub fn validate_policy(policy: &Value) -> Result<(), String> {
    parse_policy(policy).map(|_| ())
}

fn read_capped(path: &Path, cap: usize, what: &str) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path)
        .map_err(|_| format!("{what}: {} is not readable", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{what}: {} is not a regular file", path.display()));
    }
    if meta.len() > cap as u64 {
        return Err(format!(
            "{what}: {} exceeds the {cap} byte limit",
            path.display()
        ));
    }
    let bytes =
        std::fs::read(path).map_err(|_| format!("{what}: {} could not be read", path.display()))?;
    if bytes.len() > cap {
        return Err(format!(
            "{what}: {} exceeds the {cap} byte limit",
            path.display()
        ));
    }
    Ok(bytes)
}

/// Redirects may never leave the origin of the pinned source URL.
fn same_origin(pinned: &Url, candidate: &str) -> Result<(), String> {
    let next = Url::parse(candidate)
        .map_err(|_| "handbook fetch redirect target is invalid".to_string())?;
    let same = next.scheme() == pinned.scheme()
        && next.host_str().is_some_and(|host| {
            pinned
                .host_str()
                .is_some_and(|pinned| host.eq_ignore_ascii_case(pinned))
        })
        && next.port_or_known_default() == pinned.port_or_known_default();
    if same {
        Ok(())
    } else {
        Err("handbook fetch left the pinned source origin".into())
    }
}

/// Fetch one mirror file. `None` fetches the manifest itself; a name resolves
/// inside the local mirror directory or against the pinned manifest URL.
fn fetch_bytes_from(
    source: &Source,
    name: Option<&str>,
    cap: usize,
    what: &str,
) -> Result<Vec<u8>, String> {
    match source {
        Source::Local { dir } => match name {
            None => read_capped(&dir.join(MANIFEST_FILE), cap, what),
            Some(name) => read_capped(&dir.join(name), cap, what),
        },
        Source::Https { base } => {
            let url = match name {
                None => base.clone(),
                Some(name) => base.join(name).map_err(|_| {
                    format!("{what}: {name} cannot be resolved against the source URL")
                })?,
            };
            // The pinned authority is the only destination; every redirect must
            // stay on the pinned origin.
            same_origin(base, url.as_str())?;
            let destinations = Destinations {
                allowlist: vec![authority(base)],
                ..Default::default()
            };
            let origin = base.clone();
            let policy = move |from: &str, to: &str| -> Result<(), String> {
                let _ = from;
                same_origin(&origin, to)
            };
            web_fetch::fetch_bytes(url.as_str(), cap, destinations, Some(&policy))
        }
    }
}

fn blob_path(root: &Path, digest: &str) -> PathBuf {
    root.join("blobs").join(&digest[..2]).join(digest)
}

/// Publish a complete file without replacing a concurrent writer's version.
fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    let result = (|| -> Result<(), String> {
        use std::io::Write;
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        drop(file);
        match std::fs::hard_link(&tmp, path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                if std::fs::read(path).map_err(|e| e.to_string())? == bytes {
                    Ok(())
                } else {
                    Err(format!(
                        "{} already contains different bytes",
                        path.display()
                    ))
                }
            }
            Err(e) => Err(format!("commit of {} failed: {e}", path.display())),
        }
    })();
    let _ = std::fs::remove_file(&tmp);
    result
}

/// Fetch every declared package file, verify its exact size and digest, and
/// commit it content-addressed. Existing blobs are re-verified, never trusted
/// blindly. Returns the tool metadata for the response; nothing is executed.
fn materialize_tools(root: &Path, source: &Source, tools: &[Tool]) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut names = BTreeMap::new();
    for tool in tools {
        if !valid_id(&tool.name, MAX_ID) {
            return Err(format!("tool name {} is invalid", tool.name));
        }
        if names.insert(tool.name.clone(), ()).is_some() {
            return Err(format!("tool {} appears twice", tool.name));
        }
        line_field(&tool.version, TOOL_VERSION_MAX, "tool version")?;
        let mut file_names = BTreeMap::new();
        let mut files = Vec::new();
        for file in &tool.files {
            if !valid_rel_name(&file.name) {
                return Err(format!(
                    "package file name {} is not a safe relative name",
                    file.name
                ));
            }
            if file_names.insert(file.name.clone(), ()).is_some() {
                return Err(format!(
                    "file {} appears twice in tool {}",
                    file.name, tool.name
                ));
            }
            if !valid_hex64(&file.sha256) {
                return Err(format!(
                    "file {}: digest must be 64 lowercase hex characters",
                    file.name
                ));
            }
            if file.bytes > TOOL_FILE_MAX_BYTES as u64 {
                return Err(format!(
                    "file {}: package files are limited to {TOOL_FILE_MAX_BYTES} bytes",
                    file.name
                ));
            }
            let path = blob_path(root, &file.sha256);
            if path.exists() {
                // A retained blob is re-verified on every refresh: content is
                // addressed by digest, so a corrupt file must fail closed.
                let stored = std::fs::read(&path)
                    .map_err(|e| format!("stored blob {}: {e}", file.sha256))?;
                if stored.len() as u64 != file.bytes || sha256_hex(&stored) != file.sha256 {
                    return Err(format!(
                        "stored blob {} does not match its digest",
                        file.sha256
                    ));
                }
            } else {
                let bytes = fetch_bytes_from(
                    source,
                    Some(&file.name),
                    TOOL_FILE_MAX_BYTES,
                    "handbook package file",
                )?;
                if bytes.len() as u64 != file.bytes {
                    return Err(format!(
                        "{}: size mismatch (declared {} bytes)",
                        file.name, file.bytes
                    ));
                }
                if sha256_hex(&bytes) != file.sha256 {
                    return Err(format!("{}: digest mismatch", file.name));
                }
                write_atomic(&path, &bytes)?;
            }
            files.push(json!({
                "name": file.name,
                "sha256": file.sha256,
                "bytes": file.bytes,
                "blob": format!("blobs/{}/{}", &file.sha256[..2], file.sha256),
            }));
        }
        out.push(json!({"name": tool.name, "version": tool.version, "files": files}));
    }
    Ok(out)
}

/// Retain the fetched manifest bytes under an immutable version label. This
/// atomic commit is the store's activation step; the parent owns the
/// snapshot-level activation and rollback.
fn store_version(root: &Path, version: &str, raw: &[u8]) -> Result<(), String> {
    let path = root.join("versions").join(version).join(MANIFEST_FILE);
    if path.exists() {
        let stored = std::fs::read(&path).map_err(|e| format!("stored version {version}: {e}"))?;
        if stored != raw {
            return Err(format!(
                "handbook version {version} is immutable and different content was offered"
            ));
        }
        return Ok(());
    }
    write_atomic(&path, raw)
}

fn validate_payload(policy: &LoadedPolicy, payload: &Payload) -> Result<(), String> {
    if !valid_id(&payload.version, MAX_ID) {
        return Err(format!(
            "handbook version {} is not a safe version label",
            payload.version
        ));
    }
    let sdk = Version::parse(&payload.sdk)
        .map_err(|_| format!("handbook sdk {} is not a valid semver version", payload.sdk))?;
    if !valid_target(&payload.target) {
        return Err(format!(
            "handbook target {} is not a valid target id",
            payload.target
        ));
    }
    if !policy.sdk.matches(&sdk) {
        return Err(format!(
            "handbook sdk {} does not satisfy the policy pin {}",
            payload.sdk, policy.sdk
        ));
    }
    if policy.target != payload.target {
        return Err(format!(
            "handbook target {} does not match the policy pin {}",
            payload.target, policy.target
        ));
    }
    if payload.documents.is_empty() && payload.tools.is_empty() {
        return Err("handbook update carries no documents and no tools".into());
    }
    for document in &payload.documents {
        if document.target != payload.target {
            return Err(format!(
                "document {} targets {}, but the update is for {}",
                document.title, document.target, payload.target
            ));
        }
        if !matches!(document.kind.as_str(), "vendor" | "measured" | "procedure") {
            return Err(format!(
                "document kind {} is not vendor, measured or procedure",
                document.kind
            ));
        }
        line_field(&document.title, TITLE_MAX, "document title")?;
        line_field(&document.source, SOURCE_MAX, "document source")?;
        line_field(&document.revision, REVISION_MAX, "document revision")?;
        body_field(&document.body, "document body")?;
    }
    Ok(())
}

/// Validate one update against the pinned policy, materialize its content and
/// retain it. Returns the validated update version; the caller decides when
/// the snapshot is finally activated.
pub fn refresh(
    root: &Path,
    policy: &Value,
    approved_digest: Option<&str>,
) -> Result<Value, String> {
    let policy = parse_policy(policy)?;
    let raw = fetch_bytes_from(
        &policy.source,
        None,
        MANIFEST_MAX_BYTES,
        "handbook manifest",
    )?;
    let digest = sha256_hex(&raw);
    // The signature binds the canonical payload bytes exactly as the file
    // carries them, so the payload is lifted out of a loose parse; the strict
    // parse below validates the full schema of the same bytes.
    let envelope: Value = serde_json::from_slice(&raw)
        .map_err(|e| format!("handbook manifest is not valid JSON: {e}"))?;
    let payload_value = envelope
        .get("payload")
        .filter(|v| v.is_object())
        .ok_or("handbook manifest has no payload object")?
        .clone();
    let manifest: Manifest =
        serde_json::from_slice(&raw).map_err(|e| format!("handbook manifest is invalid: {e}"))?;
    match (manifest.publisher.as_deref(), manifest.signature.as_deref()) {
        (Some(id), Some(sig)) => {
            let key = policy
                .publishers
                .get(id)
                .cloned()
                .ok_or_else(|| format!("publisher {id} is not an allowed publisher key"))?;
            // An invalid signature is rejected even when a digest is approved:
            // manual approval never overrides a broken signature.
            let signed = canonical(&payload_value)?;
            if !signature_valid(&key, &signed, sig) {
                return Err("publisher signature is invalid".into());
            }
        }
        (None, None) => {}
        _ => return Err("publisher and signature must appear together".into()),
    }
    if let Some(approved) = approved_digest {
        if !valid_hex64(approved) {
            return Err("approved digest must be 64 lowercase hex characters".into());
        }
        if approved != digest {
            return Err("approved digest does not match the fetched manifest".into());
        }
    }
    if manifest.publisher.is_none() && approved_digest.is_none() {
        return Err("An unsigned handbook update needs an approved digest.".into());
    }
    validate_payload(&policy, &manifest.payload)?;
    let tools = materialize_tools(root, &policy.source, &manifest.payload.tools)?;
    store_version(root, &manifest.payload.version, &raw)?;
    Ok(json!({
        "version": manifest.payload.version,
        "sdk": manifest.payload.sdk,
        "target": manifest.payload.target,
        "documents": manifest.payload.documents.iter().map(|document| json!({
            "target": document.target,
            "kind": document.kind,
            "title": document.title,
            "body": document.body,
            "source": document.source,
            "revision": document.revision,
        })).collect::<Vec<_>>(),
        "tools": tools,
        "manifest_sha256": digest,
        "publisher": manifest.publisher.as_deref(),
        "approval": if manifest.publisher.is_some() {
            "signature"
        } else {
            "approved-digest"
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{Ed25519KeyPair, KeyPair};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "entropy-handbook-updates-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    const KEY_ID: &str = "amdgpu-notes";

    #[test]
    fn immutable_commit_rechecks_the_destination_after_staging() {
        let dir = temp_dir("commit");
        let dest = dir.join("manifest.json");
        std::fs::write(&dest, b"winner").unwrap();
        write_atomic(&dest, b"winner").unwrap();
        assert!(write_atomic(&dest, b"late writer").is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"winner");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn package_names_cannot_change_the_pinned_url() {
        for name in ["https:other", "bin/a#b", "bin/a?query", "%2e%2e/tool"] {
            assert!(!valid_rel_name(name), "{name}");
        }
    }

    /// Deterministic publisher fixtures. The controller side only ever holds
    /// the 32-byte public key; the private key stays with the publisher.
    fn test_key_pair() -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[0x42u8; 32]).expect("test seed")
    }

    fn second_key_pair() -> Ed25519KeyPair {
        Ed25519KeyPair::from_seed_unchecked(&[0x43u8; 32]).expect("test seed")
    }

    fn test_public_key() -> String {
        STANDARD_NO_PAD.encode(test_key_pair().public_key().as_ref())
    }

    fn policy_json(source: Value) -> Value {
        json!({
            "source": source,
            "publishers": [{"id": KEY_ID, "key": test_public_key()}],
            "sdk": "^0.4",
            "target": "gfx1151",
        })
    }

    fn local_source(dir: &Path) -> Value {
        json!({"kind": "local", "path": dir.to_string_lossy()})
    }

    fn document(target: &str, kind: &str, title: &str, body: &str) -> Value {
        json!({"target": target, "kind": kind, "title": title, "body": body,
               "source": "vendor manual 2026-12", "revision": "r1"})
    }

    /// The manifest JSON shape of one declared package file.
    fn file_json(file: &ToolFile) -> Value {
        json!({"name": file.name, "sha256": file.sha256, "bytes": file.bytes})
    }

    fn write_tool_file(mirror: &Path, name: &str, content: &[u8]) -> ToolFile {
        std::fs::create_dir_all(mirror.join(name.rsplit_once('/').map_or("", |(d, _)| d)))
            .expect("file dir");
        std::fs::write(mirror.join(name), content).expect("tool file write");
        ToolFile {
            name: name.into(),
            sha256: sha256_hex(content),
            bytes: content.len() as u64,
        }
    }

    /// Write a signed or unsigned manifest into a mirror directory and return
    /// the raw bytes exactly as stored. A signed manifest is signed with a
    /// real ED25519 key pair over the canonical payload.
    fn write_manifest(
        dir: &Path,
        payload: Value,
        publisher: Option<(&str, &Ed25519KeyPair)>,
    ) -> Vec<u8> {
        let mut envelope = json!({"payload": payload});
        if let Some((id, key_pair)) = publisher {
            let signed = canonical(&envelope["payload"]).expect("canonical payload");
            envelope["publisher"] = json!(id);
            envelope["signature"] = json!(STANDARD_NO_PAD.encode(key_pair.sign(&signed).as_ref()));
        }
        let raw = serde_json::to_vec_pretty(&envelope).expect("manifest");
        std::fs::create_dir_all(dir).expect("mirror dir");
        std::fs::write(dir.join(MANIFEST_FILE), &raw).expect("manifest write");
        raw
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else {
                    out.push(path);
                }
            }
        }
        out
    }

    fn assert_no_temp_files(root: &Path) {
        let leftovers: Vec<_> = walk(root)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "tmp" || e == "part"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn a_signed_refresh_stores_only_verified_material() {
        let root = temp_dir("signed");
        let mirror = temp_dir("signed-mirror");
        let file_a = write_tool_file(&mirror, "tools/rmsnorm", b"rmsnorm payload");
        let file_b = write_tool_file(&mirror, "tools/rmsnorm.shim", b"shim bytes");
        let payload = json!({
            "version": "2026.12.17-1",
            "sdk": "0.4.2",
            "target": "gfx1151",
            "documents": [
                document("gfx1151", "vendor", "LDS layout", "Local data share layout notes."),
                document("gfx1151", "procedure", "Wave32 checks", "Run the wave32 checks."),
            ],
            "tools": [{"name": "loom-rmsnorm", "version": "1.0.0",
                        "files": [file_json(&file_a), file_json(&file_b)]}],
        });
        let raw = write_manifest(&mirror, payload, Some((KEY_ID, &test_key_pair())));
        let digest = sha256_hex(&raw);

        let value = refresh(&root, &policy_json(local_source(&mirror)), None).expect("refresh");

        // The response is the validated manifest version.
        assert_eq!(value["version"], json!("2026.12.17-1"));
        assert_eq!(value["sdk"], json!("0.4.2"));
        assert_eq!(value["target"], json!("gfx1151"));
        assert_eq!(value["publisher"], json!(KEY_ID));
        assert_eq!(value["approval"], json!("signature"));
        assert_eq!(value["manifest_sha256"], json!(digest));
        assert_eq!(value["documents"].as_array().expect("documents").len(), 2);
        assert_eq!(value["documents"][0]["title"], json!("LDS layout"));
        assert_eq!(value["documents"][0]["kind"], json!("vendor"));
        for doc in value["documents"].as_array().expect("documents") {
            let mut keys: Vec<&String> = doc.as_object().expect("doc").keys().collect();
            keys.sort();
            assert_eq!(
                keys,
                ["body", "kind", "revision", "source", "target", "title"]
            );
        }
        assert_eq!(value["tools"].as_array().expect("tools").len(), 1);
        assert_eq!(value["tools"][0]["name"], json!("loom-rmsnorm"));
        assert_eq!(
            value["tools"][0]["files"].as_array().expect("files").len(),
            2
        );
        assert_eq!(
            value["tools"][0]["files"][0]["blob"],
            json!(format!("blobs/{}/{}", &file_a.sha256[..2], file_a.sha256))
        );

        // Content-addressed material exists with the exact declared bytes.
        for file in [file_a, file_b] {
            let blob = root
                .join("blobs")
                .join(&file.sha256[..2])
                .join(&file.sha256);
            assert!(blob.is_file(), "blob {} missing", blob.display());
        }
        // The retained version holds the exact fetched bytes.
        let retained = root
            .join("versions")
            .join("2026.12.17-1")
            .join(MANIFEST_FILE);
        assert_eq!(std::fs::read(&retained).expect("retained"), raw);
        // No temp files are left behind and no key material is persisted:
        // the store holds the manifest and content-addressed bytes only.
        assert_no_temp_files(&root);
        let persisted = walk(&root)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .map(|p| std::fs::read_to_string(&p).expect("read"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !persisted.contains(&test_public_key()),
            "no publisher key material may be persisted"
        );
    }

    #[test]
    fn an_identical_refresh_is_idempotent() {
        let root = temp_dir("idempotent");
        let mirror = temp_dir("idempotent-mirror");
        let file = write_tool_file(&mirror, "tools/x.bin", b"content");
        let payload = json!({
            "version": "v2", "sdk": "0.4.2", "target": "gfx1151",
            "documents": [document("gfx1151", "measured", "Noise floor", "Measured noise floor.")],
            "tools": [{"name": "x", "version": "0.1.0", "files": [file_json(&file)]}],
        });
        write_manifest(&mirror, payload, Some((KEY_ID, &test_key_pair())));
        let first = refresh(&root, &policy_json(local_source(&mirror)), None).expect("first");
        let second = refresh(&root, &policy_json(local_source(&mirror)), None).expect("second");
        assert_eq!(first, second);
    }

    #[test]
    fn a_version_label_cannot_change_under_it() {
        let root = temp_dir("immutable");
        let mirror = temp_dir("immutable-mirror");
        write_manifest(
            &mirror,
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "vendor", "A", "body one")]}),
            Some((KEY_ID, &test_key_pair())),
        );
        refresh(&root, &policy_json(local_source(&mirror)), None).expect("first");
        write_manifest(
            &mirror,
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "vendor", "A", "body two")]}),
            Some((KEY_ID, &test_key_pair())),
        );
        let err = refresh(&root, &policy_json(local_source(&mirror)), None)
            .expect_err("immutable version");
        assert!(err.contains("immutable"), "{err}");
    }

    #[test]
    fn an_invalid_signature_is_rejected_even_with_an_approved_digest() {
        let root = temp_dir("bad-signature");
        let mirror = temp_dir("bad-signature-mirror");
        // Signed by a different publisher key than the policy allows.
        let raw = write_manifest(
            &mirror,
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "vendor", "A", "body")]}),
            Some((KEY_ID, &second_key_pair())),
        );
        let digest = sha256_hex(&raw);
        let err = refresh(&root, &policy_json(local_source(&mirror)), Some(&digest))
            .expect_err("invalid signature");
        assert!(err.contains("signature"), "{err}");
        // Nothing was retained.
        assert!(!root.join("versions").join("v1").exists());
    }

    #[test]
    fn a_tampered_payload_fails_the_signature() {
        let root = temp_dir("tampered");
        let mirror = temp_dir("tampered-mirror");
        let raw = write_manifest(
            &mirror,
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "vendor", "A", "original")]}),
            Some((KEY_ID, &test_key_pair())),
        );
        // Change one body word in place without re-signing.
        let text = String::from_utf8(raw.clone()).expect("manifest is utf-8");
        let tampered = text.replace("original", "poisoned!");
        assert_ne!(tampered, text);
        std::fs::write(mirror.join(MANIFEST_FILE), tampered.as_bytes()).expect("tamper");
        let err = refresh(&root, &policy_json(local_source(&mirror)), None)
            .expect_err("tampered payload");
        assert!(err.contains("signature"), "{err}");
    }

    #[test]
    fn malformed_publisher_signatures_are_rejected() {
        let root = temp_dir("malformed");
        let mirror = temp_dir("malformed-mirror");
        let wrong_length = STANDARD_NO_PAD.encode([0u8; 32]);
        for signature in ["not base64!!", wrong_length.as_str()] {
            write_manifest(
                &mirror,
                json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                       "documents": [document("gfx1151", "vendor", "A", "body")]}),
                Some((KEY_ID, &test_key_pair())),
            );
            // Overwrite the signature field with a malformed value.
            let raw = std::fs::read(mirror.join(MANIFEST_FILE)).expect("read");
            let mut envelope: Value = serde_json::from_slice(&raw).expect("parse");
            envelope["signature"] = json!(signature);
            let raw = serde_json::to_vec_pretty(&envelope).expect("rebuild");
            std::fs::write(mirror.join(MANIFEST_FILE), &raw).expect("write");
            let err = refresh(&root, &policy_json(local_source(&mirror)), None)
                .expect_err("malformed signature");
            assert!(err.contains("signature"), "{err}");
        }
    }

    #[test]
    fn an_unsigned_refresh_needs_the_exact_approved_digest() {
        let root = temp_dir("unsigned");
        let mirror = temp_dir("unsigned-mirror");
        let raw = write_manifest(
            &mirror,
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "procedure", "A", "body")]}),
            None,
        );
        let policy = policy_json(local_source(&mirror));
        let err = refresh(&root, &policy, None).expect_err("unsigned without approval");
        assert!(err.contains("approved digest"), "{err}");
        let wrong = "0".repeat(64);
        let err = refresh(&root, &policy, Some(&wrong)).expect_err("wrong digest");
        assert!(err.contains("does not match"), "{err}");
        let malformed = sha256_hex(&raw).to_uppercase();
        let err = refresh(&root, &policy, Some(&malformed)).expect_err("malformed digest");
        assert!(err.contains("64 lowercase hex"), "{err}");
        let value = refresh(&root, &policy, Some(&sha256_hex(&raw))).expect("approved");
        assert_eq!(value["approval"], json!("approved-digest"));
        assert_eq!(value["publisher"], Value::Null);
        assert_eq!(value["manifest_sha256"], json!(sha256_hex(&raw)));
    }

    #[test]
    fn a_publisher_outside_the_policy_is_rejected() {
        let root = temp_dir("unknown-publisher");
        let mirror = temp_dir("unknown-publisher-mirror");
        write_manifest(
            &mirror,
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "vendor", "A", "body")]}),
            Some(("someone-else", &second_key_pair())),
        );
        let err = refresh(&root, &policy_json(local_source(&mirror)), None)
            .expect_err("unknown publisher");
        assert!(err.contains("not an allowed publisher"), "{err}");
    }

    #[test]
    fn policy_pins_for_sdk_and_target_are_enforced() {
        let root = temp_dir("pins");
        let mirror = temp_dir("pins-mirror");
        write_manifest(
            &mirror,
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "vendor", "A", "body")]}),
            Some((KEY_ID, &test_key_pair())),
        );
        let policy_with = |sdk: &str, target: &str| {
            json!({
                "source": local_source(&mirror),
                "publishers": [{"id": KEY_ID, "key": test_public_key()}],
                "sdk": sdk,
                "target": target,
            })
        };
        // A matching pin accepts.
        refresh(&root, &policy_with("^0.4", "gfx1151"), None).expect("matching pins");
        // An sdk requirement that does not match refuses.
        let err = refresh(&root, &policy_with("^1.0", "gfx1151"), None).expect_err("sdk pin");
        assert!(err.contains("policy pin"), "{err}");
        // A target pin that does not match refuses.
        let err = refresh(&root, &policy_with("^0.4", "gfx1200"), None).expect_err("target pin");
        assert!(err.contains("policy pin"), "{err}");
        // An invalid requirement is a policy error.
        let err =
            refresh(&root, &policy_with("not-semver", "gfx1151"), None).expect_err("invalid pin");
        assert!(err.contains("semver"), "{err}");
    }

    #[test]
    fn validate_policy_requires_pinned_sources_keys_and_targets() {
        // A complete policy validates.
        let good = json!({
            "source": {"kind": "local", "path": "/srv/mirror"},
            "publishers": [{"id": KEY_ID, "key": test_public_key()}],
            "sdk": "^0.4",
            "target": "gfx1151",
        });
        validate_policy(&good).expect("complete policy");
        // The sdk and target pins are required on every policy.
        let mut missing_sdk = good.clone();
        missing_sdk.as_object_mut().expect("object").remove("sdk");
        let err = validate_policy(&missing_sdk).expect_err("missing sdk pin");
        assert!(err.contains("sdk"), "{err}");
        let mut missing_target = good.clone();
        missing_target
            .as_object_mut()
            .expect("object")
            .remove("target");
        let err = validate_policy(&missing_target).expect_err("missing target pin");
        assert!(err.contains("target"), "{err}");
        // Publisher keys are required and must be 32-byte public keys.
        let mut no_publishers = good.clone();
        no_publishers
            .as_object_mut()
            .expect("object")
            .remove("publishers");
        let err = validate_policy(&no_publishers).expect_err("no publishers");
        assert!(err.contains("publisher keys"), "{err}");
        let short_key = STANDARD_NO_PAD.encode([0x42u8; 31]);
        let mut bad_key = good.clone();
        bad_key["publishers"][0]["key"] = json!(short_key);
        let err = validate_policy(&bad_key).expect_err("short key");
        assert!(err.contains("32 bytes"), "{err}");
        // An unknown field, an unknown source kind and a relative path all fail.
        let mut extra = good.clone();
        extra["extra"] = json!(true);
        assert!(validate_policy(&extra).is_err());
        let mut unknown_kind = good.clone();
        unknown_kind["source"] = json!({"kind": "ftp", "path": "/x"});
        let err = validate_policy(&unknown_kind).expect_err("unknown kind");
        assert!(err.contains("local or https"), "{err}");
        let mut relative = good.clone();
        relative["source"] = json!({"kind": "local", "path": "mirror"});
        let err = validate_policy(&relative).expect_err("relative path");
        assert!(err.contains("absolute"), "{err}");
        // An https source must use the https scheme.
        let mut http = good.clone();
        http["source"] = json!({"kind": "https", "url": "http://mirror.example/m.json"});
        let err = validate_policy(&http).expect_err("http scheme");
        assert!(err.contains("https"), "{err}");
    }

    #[test]
    fn documents_must_be_well_formed() {
        let root = temp_dir("documents");
        let mirror = temp_dir("documents-mirror");
        let cases: [(Value, &str); 4] = [
            (
                json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                       "documents": [document("gfx1200", "vendor", "A", "body")]}),
                "update is for",
            ),
            (
                json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                       "documents": [document("gfx1151", "rumor", "A", "body")]}),
                "not vendor",
            ),
            (
                json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                       "documents": [{"target": "gfx1151", "kind": "vendor", "title": "A",
                                       "body": "b", "source": "s"}]}),
                "invalid",
            ),
            (
                json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                       "documents": [document("gfx1151", "vendor", "A", "")]}),
                "non-empty",
            ),
        ];
        for (payload, expected) in cases {
            write_manifest(&mirror, payload, Some((KEY_ID, &test_key_pair())));
            let err = refresh(&root, &policy_json(local_source(&mirror)), None)
                .expect_err("invalid document");
            assert!(err.contains(expected), "{err} does not contain {expected}");
        }
    }

    #[test]
    fn package_files_must_match_their_declared_digest_and_size() {
        let root = temp_dir("file-digest");
        let mirror = temp_dir("file-digest-mirror");
        let good = write_tool_file(&mirror, "tools/ok.bin", b"good bytes");
        let mut bad = good.clone();
        bad.name = "tools/bad.bin".into();
        bad.sha256 = sha256_hex(b"other bytes");
        std::fs::write(mirror.join("tools/bad.bin"), b"good bytes").expect("write");
        let mut wrong_size = good.clone();
        wrong_size.name = "tools/ok2.bin".into();
        std::fs::write(mirror.join("tools/ok2.bin"), b"good bytes").expect("write");
        wrong_size.bytes = good.bytes + 1;
        let payload = |files: Vec<Value>| {
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "vendor", "A", "body")],
                   "tools": [{"name": "t", "version": "0.1.0", "files": files}]})
        };
        let policy = policy_json(local_source(&mirror));
        // Digest mismatch.
        write_manifest(
            &mirror,
            payload(vec![file_json(&bad)]),
            Some((KEY_ID, &test_key_pair())),
        );
        let err = refresh(&root, &policy, None).expect_err("digest mismatch");
        assert!(err.contains("digest mismatch"), "{err}");
        // Size mismatch fails closed even when the bytes are found.
        write_manifest(
            &mirror,
            payload(vec![file_json(&wrong_size)]),
            Some((KEY_ID, &test_key_pair())),
        );
        let err = refresh(&root, &policy, None).expect_err("size mismatch");
        assert!(err.contains("size mismatch"), "{err}");
        // A good file commits; a later bad file fails the refresh. The good
        // blob is immutable content a concurrent refresh may use, so rollback
        // keeps it; only uncommitted temp files may be removed.
        write_manifest(
            &mirror,
            payload(vec![file_json(&good), file_json(&bad)]),
            Some((KEY_ID, &test_key_pair())),
        );
        let err = refresh(&root, &policy, None).expect_err("failed refresh");
        assert!(err.contains("digest mismatch"), "{err}");
        let blob = root
            .join("blobs")
            .join(&good.sha256[..2])
            .join(&good.sha256);
        assert!(
            blob.is_file(),
            "a committed blob is immutable and must survive"
        );
        assert!(!root.join("versions").join("v1").exists());
        assert_no_temp_files(&root);
    }

    #[test]
    fn a_failed_refresh_keeps_retained_versions_intact() {
        let root = temp_dir("retained");
        let mirror = temp_dir("retained-mirror");
        let good = write_tool_file(&mirror, "tools/ok.bin", b"good bytes");
        write_manifest(
            &mirror,
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "vendor", "A", "body")],
                   "tools": [{"name": "t", "version": "0.1.0", "files": [file_json(&good)]}]}),
            Some((KEY_ID, &test_key_pair())),
        );
        refresh(&root, &policy_json(local_source(&mirror)), None).expect("v1");
        let blob = root
            .join("blobs")
            .join(&good.sha256[..2])
            .join(&good.sha256);
        assert!(blob.is_file());
        // A second version with one corrupt declared file must fail and leave
        // the retained v1 untouched.
        let mut corrupt = good.clone();
        corrupt.sha256 = "f".repeat(64);
        write_manifest(
            &mirror,
            json!({"version": "v2", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "vendor", "A", "body")],
                   "tools": [{"name": "t", "version": "0.2.0", "files": [file_json(&corrupt)]}]}),
            Some((KEY_ID, &test_key_pair())),
        );
        let err =
            refresh(&root, &policy_json(local_source(&mirror)), None).expect_err("corrupt file");
        assert!(err.contains("digest mismatch"), "{err}");
        assert!(blob.is_file(), "the pre-existing blob must survive");
        assert!(root
            .join("versions")
            .join("v1")
            .join(MANIFEST_FILE)
            .is_file());
        assert!(!root.join("versions").join("v2").exists());
        assert_no_temp_files(&root);
    }

    #[test]
    fn unsafe_paths_and_names_are_rejected() {
        let root = temp_dir("names");
        let mirror = temp_dir("names-mirror");
        // A missing mirror fails honestly.
        let missing = local_source(&temp_dir("names-absent").join("nope"));
        let err = refresh(&root, &policy_json(missing), None).expect_err("missing mirror");
        assert!(err.contains("handbook manifest"), "{err}");
        // Traversal and absolute file names never resolve inside the mirror.
        for name in ["../escape", "/etc/passwd", "tools//x", "tools/./x", ""] {
            let file = ToolFile {
                name: name.into(),
                sha256: "a".repeat(64),
                bytes: 0,
            };
            write_manifest(
                &mirror,
                json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                       "documents": [document("gfx1151", "vendor", "A", "body")],
                       "tools": [{"name": "t", "version": "0.1.0",
                                   "files": [file_json(&file)]}]}),
                Some((KEY_ID, &test_key_pair())),
            );
            let err =
                refresh(&root, &policy_json(local_source(&mirror)), None).expect_err("unsafe name");
            assert!(err.contains("safe relative name"), "{err}");
        }
    }

    #[test]
    fn an_oversized_manifest_is_refused() {
        let root = temp_dir("oversized");
        let mirror = temp_dir("oversized-mirror");
        let big = "x".repeat(MANIFEST_MAX_BYTES + 1);
        write_manifest(
            &mirror,
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151",
                   "documents": [document("gfx1151", "vendor", "A", &big)]}),
            Some((KEY_ID, &test_key_pair())),
        );
        let err = refresh(&root, &policy_json(local_source(&mirror)), None).expect_err("oversized");
        assert!(err.contains("exceeds"), "{err}");
    }

    #[test]
    fn redirects_may_not_leave_the_pinned_origin() {
        let pinned = Url::parse("https://mirror.example:8443/handbook/manifest.json").unwrap();
        assert!(same_origin(&pinned, "https://mirror.example:8443/handbook/other.json").is_ok());
        assert!(same_origin(&pinned, "https://MIRROR.example:8443/x").is_ok());
        assert!(same_origin(&pinned, "https://other.example:8443/x").is_err());
        assert!(same_origin(&pinned, "https://mirror.example:9443/x").is_err());
        assert!(same_origin(&pinned, "http://mirror.example:8443/x").is_err());
        assert!(same_origin(&pinned, "not a url").is_err());
    }

    #[test]
    fn an_empty_update_is_refused() {
        let root = temp_dir("empty");
        let mirror = temp_dir("empty-mirror");
        write_manifest(
            &mirror,
            json!({"version": "v1", "sdk": "0.4.2", "target": "gfx1151", "documents": []}),
            Some((KEY_ID, &test_key_pair())),
        );
        let err =
            refresh(&root, &policy_json(local_source(&mirror)), None).expect_err("empty update");
        assert!(err.contains("no documents and no tools"), "{err}");
    }
}
