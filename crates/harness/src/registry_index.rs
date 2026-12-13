//! Read-only index of public skill and MCP server directories.
//!
//! Sources, chosen for what each publisher documents:
//! - skills.sh: its sitemap lists skill pages as `owner/repo/skill`. Its JSON
//!   API needs authentication and its robots file disallows `/api/`, so this
//!   index never calls it. Previews come from GitHub raw files.
//! - The official MCP Registry: a documented JSON API with structured
//!   packages and remotes. This is the primary MCP source.
//! - MCP Market: no public API and its terms do not authorize bulk scraping.
//!   Only its sitemap is listed, and a detail page is fetched only when an
//!   operator opens one entry.
//!
//! Indexing never installs, trusts or runs anything. Every fetched field is
//! untrusted text. Imports create untrusted catalog records.

use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

const MAX_PREVIEW_BYTES: usize = 64 * 1024;

/// Largest response a registry read buffers. Sitemaps and registry pages are
/// far below this; a host that exceeds it is refused instead of buffered
/// without bound.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryEndpoints {
    pub skills_site: String,
    pub github_raw: String,
    pub mcp_registry: String,
    pub mcp_market: String,
}

impl Default for RegistryEndpoints {
    fn default() -> Self {
        Self {
            skills_site: "https://www.skills.sh".to_string(),
            github_raw: "https://raw.githubusercontent.com".to_string(),
            mcp_registry: "https://registry.modelcontextprotocol.io".to_string(),
            mcp_market: "https://mcpmarket.com".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegistryEntry {
    pub source: String,
    pub key: String,
    pub kind: String,
    pub name: String,
    pub description: String,
    pub url: String,
    pub data: Value,
    pub fetched_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SyncReport {
    pub source: String,
    pub fetched: usize,
    pub stored: usize,
    pub next: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillPreview {
    pub key: String,
    pub url: String,
    pub content: String,
    pub sha256: String,
    pub truncated: bool,
    pub name: String,
    pub description: String,
    pub install_command: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegistryStats {
    pub source: String,
    pub kind: String,
    pub entries: usize,
    pub last_fetched: Option<DateTime<Utc>>,
}

#[derive(Debug)]
pub struct RegistryIndex {
    conn: Mutex<Connection>,
    endpoints: RegistryEndpoints,
}

fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent("entropy-harness registry-index")
        .build()
        .map_err(|e| e.to_string())
}

fn get_text(url: &str) -> Result<String, String> {
    let mut response = client()?
        .get(url)
        .send()
        .map_err(|e| format!("request to {url} failed: {e}"))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("{url} returned HTTP {status}"));
    }
    let mut writer = BoundedBody::default();
    if let Err(err) = response.copy_to(&mut writer) {
        if writer.exceeded {
            return Err(format!(
                "{url} response exceeds the {MAX_RESPONSE_BYTES} byte limit"
            ));
        }
        return Err(err.to_string());
    }
    String::from_utf8(writer.body).map_err(|e| e.to_string())
}

/// Body sink that refuses to buffer past a fixed limit.
#[derive(Default)]
struct BoundedBody {
    body: Vec<u8>,
    exceeded: bool,
}

impl std::io::Write for BoundedBody {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if self.body.len() + buf.len() > MAX_RESPONSE_BYTES {
            self.exceeded = true;
            return Err(std::io::Error::other("response limit exceeded"));
        }
        self.body.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Pull every `<loc>` value out of a sitemap without a full XML parser.
fn sitemap_locs(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<loc>") {
        let after = &rest[start + 5..];
        let Some(end) = after.find("</loc>") else {
            break;
        };
        out.push(after[..end].trim().to_string());
        rest = &after[end + 6..];
    }
    out
}

/// Minimal frontmatter reader for `name:` and `description:`.
pub(crate) fn frontmatter_field(content: &str, field: &str) -> String {
    let trimmed = content.trim_start();
    if !trimmed.starts_with("---") {
        return String::new();
    }
    let Some(end) = trimmed[3..].find("\n---") else {
        return String::new();
    };
    for line in trimmed[3..3 + end].lines() {
        let line = line.trim_start();
        if let Some(value) = line.strip_prefix(&format!("{field}:")) {
            return value
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string();
        }
    }
    String::new()
}

fn html_field(html: &str, tag: &str) -> String {
    let lower = html.to_ascii_lowercase();
    match tag {
        "title" => {
            let (Some(start), Some(end)) = (lower.find("<title>"), lower.find("</title>")) else {
                return String::new();
            };
            if end > start + 7 {
                html[start + 7..end].trim().to_string()
            } else {
                String::new()
            }
        }
        _ => {
            let needle = format!("name=\"{tag}\"");
            let Some(at) = lower.find(&needle) else {
                return String::new();
            };
            let window = &html[at.saturating_sub(200)..(at + 600).min(html.len())];
            let lw = window.to_ascii_lowercase();
            let Some(c) = lw.find("content=\"") else {
                return String::new();
            };
            let value = &window[c + 9..];
            value
                .split('"')
                .next()
                .unwrap_or("")
                .trim()
                .chars()
                .take(500)
                .collect()
        }
    }
}

impl RegistryIndex {
    pub fn open(path: &Path, endpoints: RegistryEndpoints) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS registry_entries (
                 source TEXT NOT NULL, key TEXT NOT NULL, kind TEXT NOT NULL,
                 name TEXT NOT NULL, description TEXT NOT NULL, url TEXT NOT NULL,
                 data TEXT NOT NULL, fetched_at TEXT NOT NULL,
                 PRIMARY KEY (source, key)
             );
             CREATE INDEX IF NOT EXISTS registry_entries_kind ON registry_entries (kind, name);",
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            conn: Mutex::new(conn),
            endpoints,
        })
    }

    pub fn open_in_memory(endpoints: RegistryEndpoints) -> Result<Self, String> {
        Self::open(Path::new(":memory:"), endpoints)
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.conn.lock().map_err(|e| format!("lock: {e}"))
    }

    fn store(&self, entries: &[RegistryEntry]) -> Result<usize, String> {
        let mut conn = self.lock()?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let mut stored = 0;
        for entry in entries {
            tx.execute(
                "INSERT INTO registry_entries (source, key, kind, name, description, url, data, fetched_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(source, key) DO UPDATE SET
                   name=excluded.name,
                   description=CASE WHEN excluded.description <> '' THEN excluded.description ELSE registry_entries.description END,
                   url=excluded.url, data=excluded.data, fetched_at=excluded.fetched_at",
                params![
                    entry.source,
                    entry.key,
                    entry.kind,
                    entry.name,
                    entry.description,
                    entry.url,
                    serde_json::to_string(&entry.data).map_err(|e| e.to_string())?,
                    entry.fetched_at.to_rfc3339()
                ],
            )
            .map_err(|e| e.to_string())?;
            stored += 1;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(stored)
    }

    fn parse(row: &rusqlite::Row<'_>) -> Result<RegistryEntry, rusqlite::Error> {
        let data: String = row.get(6)?;
        let at: String = row.get(7)?;
        Ok(RegistryEntry {
            source: row.get(0)?,
            key: row.get(1)?,
            kind: row.get(2)?,
            name: row.get(3)?,
            description: row.get(4)?,
            url: row.get(5)?,
            data: serde_json::from_str(&data).unwrap_or(Value::Null),
            fetched_at: at.parse().map_err(|_| rusqlite::Error::InvalidQuery)?,
        })
    }

    pub fn get(&self, source: &str, key: &str) -> Result<Option<RegistryEntry>, String> {
        let conn = self.lock()?;
        conn.query_row(
            "SELECT source, key, kind, name, description, url, data, fetched_at
             FROM registry_entries WHERE source = ?1 AND key = ?2",
            params![source, key],
            Self::parse,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// Search the local cache. An empty query lists entries by name.
    pub fn search(
        &self,
        query: &str,
        source: Option<&str>,
        kind: Option<&str>,
        limit: usize,
        offset: usize,
    ) -> Result<Vec<RegistryEntry>, String> {
        let like = format!("%{}%", query.trim().replace('%', "").replace('_', ""));
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT source, key, kind, name, description, url, data, fetched_at
                 FROM registry_entries
                 WHERE (?1 IS NULL OR source = ?1) AND (?2 IS NULL OR kind = ?2)
                   AND (?3 = '%%' OR name LIKE ?3 OR key LIKE ?3 OR description LIKE ?3)
                 ORDER BY name, key LIMIT ?4 OFFSET ?5",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(
                params![
                    source,
                    kind,
                    like,
                    limit.clamp(1, 200) as i64,
                    offset as i64
                ],
                Self::parse,
            )
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    pub fn stats(&self) -> Result<Vec<RegistryStats>, String> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT source, kind, COUNT(*), MAX(fetched_at) FROM registry_entries
                 GROUP BY source, kind ORDER BY source",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], |row| {
                let at: Option<String> = row.get(3)?;
                Ok(RegistryStats {
                    source: row.get(0)?,
                    kind: row.get(1)?,
                    entries: row.get::<_, i64>(2)? as usize,
                    last_fetched: at.and_then(|value| value.parse().ok()),
                })
            })
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(|e| e.to_string())
    }

    /// Index skills.sh through its public sitemap. `offset` and `files` bound
    /// how many sitemap files one call reads, so a sync stays polite.
    pub fn sync_skills(&self, offset: usize, files: usize) -> SyncReport {
        let mut report = SyncReport {
            source: "skills.sh".to_string(),
            ..SyncReport::default()
        };
        let base = self.endpoints.skills_site.trim_end_matches('/');
        let index = match get_text(&format!("{base}/sitemap.xml")) {
            Ok(text) => text,
            Err(err) => {
                report.error = Some(err);
                return report;
            }
        };
        let maps: Vec<String> = sitemap_locs(&index)
            .into_iter()
            .filter(|loc| loc.contains("sitemap-skills"))
            .collect();
        let end = (offset + files.clamp(1, 4)).min(maps.len());
        let now = Utc::now();
        let mut entries = Vec::new();
        for map in maps.iter().skip(offset).take(end.saturating_sub(offset)) {
            let xml = match get_text(&rewrite_origin(map, base)) {
                Ok(text) => text,
                Err(err) => {
                    report.error = Some(err);
                    break;
                }
            };
            let before = entries.len();
            for loc in sitemap_locs(&xml) {
                let path = loc.splitn(4, '/').nth(3).unwrap_or("");
                let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
                if parts.len() != 3 {
                    continue;
                }
                entries.push(RegistryEntry {
                    source: "skills.sh".to_string(),
                    key: parts.join("/"),
                    kind: "skill".to_string(),
                    name: parts[2].to_string(),
                    description: String::new(),
                    url: loc.clone(),
                    data: json!({"owner": parts[0], "repo": parts[1], "skill": parts[2]}),
                    fetched_at: now,
                });
            }
            report.fetched += entries.len() - before;
        }
        // One transaction for every fetched map: a failed sync stores nothing,
        // so no partial install can appear in the index.
        if report.error.is_none() && !entries.is_empty() {
            match self.store(&entries) {
                Ok(count) => report.stored += count,
                Err(err) => report.error = Some(err),
            }
        }
        if end < maps.len() && report.error.is_none() {
            report.next = Some(end.to_string());
        }
        report
    }

    /// Fetch a skill's SKILL.md from GitHub raw for an inert preview.
    pub fn preview_skill(&self, key: &str) -> Result<SkillPreview, String> {
        let parts: Vec<&str> = key.split('/').collect();
        if parts.len() != 3
            || parts.iter().any(|part| {
                part.is_empty()
                    || part == &".."
                    || !part
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            })
        {
            return Err("skill key must be owner/repo/skill".to_string());
        }
        let raw = self.endpoints.github_raw.trim_end_matches('/');
        let candidates = [
            format!(
                "{raw}/{0}/{1}/HEAD/skills/{2}/SKILL.md",
                parts[0], parts[1], parts[2]
            ),
            format!(
                "{raw}/{0}/{1}/HEAD/{2}/SKILL.md",
                parts[0], parts[1], parts[2]
            ),
            format!("{raw}/{0}/{1}/HEAD/SKILL.md", parts[0], parts[1]),
        ];
        let mut last_error = String::new();
        for url in candidates {
            match get_text(&url) {
                Ok(text) => {
                    let truncated = text.len() > MAX_PREVIEW_BYTES;
                    let content: String = if truncated {
                        text.chars().take(MAX_PREVIEW_BYTES).collect()
                    } else {
                        text
                    };
                    let digest = Sha256::digest(content.as_bytes()).iter().fold(
                        String::new(),
                        |mut out, byte| {
                            out.push_str(&format!("{byte:02x}"));
                            out
                        },
                    );
                    let name = frontmatter_field(&content, "name");
                    let description = frontmatter_field(&content, "description");
                    if !description.is_empty() {
                        let now = Utc::now();
                        let _ = self.store(&[RegistryEntry {
                            source: "skills.sh".to_string(),
                            key: key.to_string(),
                            kind: "skill".to_string(),
                            name: if name.is_empty() { parts[2].to_string() } else { name.clone() },
                            description: description.clone(),
                            url: url.clone(),
                            data: json!({"owner": parts[0], "repo": parts[1], "skill": parts[2], "sha256": digest}),
                            fetched_at: now,
                        }]);
                    }
                    return Ok(SkillPreview {
                        key: key.to_string(),
                        url,
                        content,
                        sha256: digest,
                        truncated,
                        name,
                        description,
                        install_command: format!(
                            "npx skills add {}/{} --skill {}",
                            parts[0], parts[1], parts[2]
                        ),
                    });
                }
                Err(err) => last_error = err,
            }
        }
        Err(format!("no SKILL.md found for {key}: {last_error}"))
    }

    /// Index the official MCP Registry. `cursor` continues a previous call.
    pub fn sync_mcp_registry(
        &self,
        search: Option<&str>,
        cursor: Option<&str>,
        limit: usize,
    ) -> SyncReport {
        let mut report = SyncReport {
            source: "mcp-registry".to_string(),
            ..SyncReport::default()
        };
        let base = self.endpoints.mcp_registry.trim_end_matches('/');
        let mut url = format!(
            "{base}/v0.1/servers?limit={}&version=latest",
            limit.clamp(1, 100)
        );
        if let Some(search) = search.filter(|value| !value.trim().is_empty()) {
            url.push_str(&format!("&search={}", url_encode(search)));
        }
        if let Some(cursor) = cursor.filter(|value| !value.is_empty()) {
            url.push_str(&format!("&cursor={}", url_encode(cursor)));
        }
        let raw = match get_text(&url) {
            Ok(text) => text,
            Err(err) => {
                report.error = Some(err);
                return report;
            }
        };
        let parsed: Value = match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(err) => {
                report.error = Some(format!("registry response could not be read: {err}"));
                return report;
            }
        };
        let now = Utc::now();
        let mut entries = Vec::new();
        for item in parsed["servers"].as_array().cloned().unwrap_or_default() {
            let server = item.get("server").cloned().unwrap_or(item);
            let name = server["name"].as_str().unwrap_or("").to_string();
            if name.is_empty() {
                continue;
            }
            entries.push(RegistryEntry {
                source: "mcp-registry".to_string(),
                key: name.clone(),
                kind: "mcp".to_string(),
                name: server["title"].as_str().unwrap_or(&name).to_string(),
                description: server["description"].as_str().unwrap_or("").to_string(),
                url: server["websiteUrl"]
                    .as_str()
                    .or_else(|| server["repository"]["url"].as_str())
                    .unwrap_or("")
                    .to_string(),
                data: server,
                fetched_at: now,
            });
        }
        report.fetched = entries.len();
        match self.store(&entries) {
            Ok(count) => report.stored = count,
            Err(err) => report.error = Some(err),
        }
        report.next = parsed["metadata"]["nextCursor"]
            .as_str()
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        report
    }

    /// List MCP Market server pages from its sitemap. This is operator
    /// triggered and bounded; it reads sitemaps only, not server pages.
    pub fn sync_mcp_market(&self, offset: usize, files: usize) -> SyncReport {
        let mut report = SyncReport {
            source: "mcpmarket".to_string(),
            ..SyncReport::default()
        };
        let base = self.endpoints.mcp_market.trim_end_matches('/');
        let index = match get_text(&format!("{base}/sitemap.xml")) {
            Ok(text) => text,
            Err(err) => {
                report.error = Some(err);
                return report;
            }
        };
        let maps: Vec<String> = sitemap_locs(&index)
            .into_iter()
            .filter(|loc| loc.contains("/sitemap/"))
            .collect();
        let end = (offset + files.clamp(1, 2)).min(maps.len());
        let now = Utc::now();
        let mut entries = Vec::new();
        for map in maps.iter().skip(offset).take(end.saturating_sub(offset)) {
            let xml = match get_text(&rewrite_origin(map, base)) {
                Ok(text) => text,
                Err(err) => {
                    report.error = Some(err);
                    break;
                }
            };
            let before = entries.len();
            for loc in sitemap_locs(&xml) {
                let Some(slug) = loc.split("/server/").nth(1) else {
                    continue;
                };
                let slug = slug.split('/').next().unwrap_or("");
                if slug.is_empty() {
                    continue;
                }
                entries.push(RegistryEntry {
                    source: "mcpmarket".to_string(),
                    key: slug.to_string(),
                    kind: "mcp".to_string(),
                    name: slug.to_string(),
                    description: String::new(),
                    url: loc.clone(),
                    data: json!({"slug": slug, "listing_only": true}),
                    fetched_at: now,
                });
            }
            report.fetched += entries.len() - before;
        }
        // One transaction for every fetched map: a failed sync stores nothing.
        if report.error.is_none() && !entries.is_empty() {
            match self.store(&entries) {
                Ok(count) => report.stored += count,
                Err(err) => report.error = Some(err),
            }
        }
        if end < maps.len() && report.error.is_none() {
            report.next = Some(end.to_string());
        }
        report
    }

    /// Fetch one MCP Market page on demand and record its title and summary.
    /// The page text is untrusted metadata only.
    pub fn mcp_market_detail(&self, slug: &str) -> Result<RegistryEntry, String> {
        if slug.is_empty()
            || !slug
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err("invalid MCP Market slug".to_string());
        }
        let base = self.endpoints.mcp_market.trim_end_matches('/');
        let url = format!("{base}/server/{slug}");
        let html = get_text(&url)?;
        let title = html_field(&html, "title");
        let description = html_field(&html, "description");
        let entry = RegistryEntry {
            source: "mcpmarket".to_string(),
            key: slug.to_string(),
            kind: "mcp".to_string(),
            name: if title.is_empty() {
                slug.to_string()
            } else {
                title
            },
            description,
            url,
            data: json!({"slug": slug, "listing_only": false}),
            fetched_at: Utc::now(),
        };
        self.store(&[entry.clone()])?;
        Ok(entry)
    }
}

/// Sitemaps may name their canonical host. Keep the configured origin so a
/// test or mirror serves the nested sitemap files too.
fn rewrite_origin(loc: &str, base: &str) -> String {
    match loc.splitn(4, '/').nth(3) {
        Some(path) if loc.starts_with("http") => format!("{base}/{path}"),
        _ => loc.to_string(),
    }
}

fn url_encode(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Convert an MCP Registry record into untrusted catalog configuration.
/// Returns the catalog name, a source label and the configuration. Secret
/// values are never copied; only variable names are kept.
pub fn mcp_config_from_entry(entry: &RegistryEntry) -> Result<(String, String, Value), String> {
    let data = &entry.data;
    let mut env_names: Vec<String> = Vec::new();
    let mut collect_env = |value: &Value| {
        for item in value.as_array().cloned().unwrap_or_default() {
            if let Some(name) = item["name"].as_str() {
                env_names.push(name.to_string());
            }
        }
    };
    if let Some(remote) = data["remotes"].as_array().and_then(|list| list.first()) {
        if let Some(url) = remote["url"].as_str() {
            return Ok((
                short_name(&entry.name, &entry.key),
                format!("{}:{}", entry.source, entry.key),
                json!({
                    "url": url,
                    "transport": remote["type"].as_str().unwrap_or("streamable-http"),
                    "env_names": [],
                    "access": {}
                }),
            ));
        }
    }
    if let Some(package) = data["packages"].as_array().and_then(|list| list.first()) {
        collect_env(&package["environmentVariables"]);
        let identifier = package["identifier"].as_str().unwrap_or("");
        let version = package["version"].as_str().unwrap_or("");
        let registry = package["registryType"].as_str().unwrap_or("");
        let spec = if version.is_empty() {
            identifier.to_string()
        } else if registry == "npm" {
            format!("{identifier}@{version}")
        } else {
            format!("{identifier}=={version}")
        };
        let (command, args): (&str, Vec<String>) = match registry {
            "npm" => ("npx", vec!["-y".to_string(), spec]),
            "pypi" => ("uvx", vec![spec]),
            other => {
                return Err(format!(
                    "package type '{other}' needs manual configuration; no command was guessed"
                ))
            }
        };
        if identifier.is_empty() {
            return Err("registry record has no package identifier".to_string());
        }
        return Ok((
            short_name(&entry.name, &entry.key),
            format!("{}:{}", entry.source, entry.key),
            json!({
                "command": command,
                "args": args,
                "transport": "stdio",
                "env_names": env_names,
                "access": {}
            }),
        ));
    }
    Err("record lists no remote or package; configure it manually".to_string())
}

fn short_name(name: &str, key: &str) -> String {
    let base = if name.trim().is_empty() { key } else { name };
    base.rsplit('/')
        .next()
        .unwrap_or(base)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect()
}
