//! Offline import of the vendored Loom skills kit.
//!
//! The kit is data: every file is hashed against its installer manifest and
//! nothing from the kit is ever executed. The installed SDK contributes its
//! capability surface only through its own `--help` text. `check_command`
//! validates old kit commands against that recorded surface and fails closed
//! on anything it cannot verify.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};
use std::process::Command;

/// The handbook target every kit procedure is scoped to.
const TARGET: &str = "gfx1151";

/// Programs hrx-loom is known to provide. A checked command may only name a
/// program from this list, and only when the installed SDK provides it.
const KNOWN_PROGRAMS: [&str; 15] = [
    "loom-benchmark",
    "loom-check",
    "loom-compile",
    "loom-compile-report",
    "loom-export-cxx",
    "loom-fetch",
    "loom-format",
    "loom-import-cxx",
    "loom-link",
    "loom-lint",
    "loom-opt",
    "loom-run",
    "loom-serve",
    "loom-serve-sandbox",
    "loom-test",
];

/// The sandbox launcher forwards everything after `--` to this program; the
/// pass-through arguments are checked against the forwarded program's surface.
const SANDBOX: &str = "loom-serve-sandbox";
const SANDBOX_FORWARD: &str = "loom-serve";

const MANIFEST: &str = ".loom-skills-install.json";
const LICENSE: &str = "LICENSE";
const NOTICES: &str = "THIRD_PARTY_NOTICES.md";
const SKILL: &str = "SKILL.md";

/// One imported skill: its folder name, the full SKILL.md text and the
/// hash-verified file inventory (kit-relative path to lowercase SHA-256).
struct Skill {
    name: String,
    text: String,
    files: BTreeMap<String, String>,
}

fn sha_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))
}

fn str_trim_eol(line: &str) -> &str {
    line.strip_suffix('\r').unwrap_or(line)
}

fn is_sha256(hash: &str) -> bool {
    hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_plain_relative(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.contains('\\')
        && !rel.contains('\0')
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Import the verified kit at `kit` (a `.opencode/skills` directory) and the
/// SDK capabilities of the locally configured `sdk_bin`, as one self-contained
/// offline snapshot. Nothing from the kit is executed; the SDK is trusted and
/// only asked for its `--help` text.
pub fn ingest(kit: &Path, sdk_bin: &Path) -> Result<Value, String> {
    if !kit.is_dir() {
        return Err(format!("the kit is not a directory: {}", kit.display()));
    }
    if !sdk_bin.is_dir() {
        return Err(format!(
            "the SDK bin is not a directory: {}",
            sdk_bin.display()
        ));
    }
    let version = installed_sdk_version(sdk_bin)?;
    // Kit provenance: the license and the third-party notices are part of the
    // vendored material and must be present.
    let license_path = kit.join(LICENSE);
    let license_bytes = read_file(&license_path)?;
    if license_bytes.is_empty() {
        return Err(format!(
            "the kit license is empty: {}",
            license_path.display()
        ));
    }
    let license_text = String::from_utf8(license_bytes.clone()).map_err(|_| {
        format!(
            "the kit license is not valid UTF-8: {}",
            license_path.display()
        )
    })?;
    let license_id = license_identifier(&license_text)?;
    let license_sha = sha_hex(&license_bytes);
    let notices_path = kit.join(NOTICES);
    let notices_bytes = read_file(&notices_path)?;
    if notices_bytes.is_empty() {
        return Err(format!(
            "the kit notices are empty: {}",
            notices_path.display()
        ));
    }
    let notices_sha = sha_hex(&notices_bytes);
    // Every skill folder must verify against its installer manifest.
    let mut entries: Vec<String> = std::fs::read_dir(kit)
        .map_err(|e| format!("cannot read the kit directory {}: {e}", kit.display()))?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    entries.sort();
    let mut skills: BTreeMap<String, Skill> = BTreeMap::new();
    let mut owner: Option<String> = None;
    for name in &entries {
        if name == LICENSE || name == NOTICES {
            continue;
        }
        let path = kit.join(name);
        if !path.is_dir() {
            return Err(format!(
                "untracked kit root entry: {name}; the kit holds skills, {LICENSE} and {NOTICES} only."
            ));
        }
        let skill = ingest_skill(kit, name, &mut owner)?;
        skills.insert(name.clone(), skill);
    }
    if skills.is_empty() {
        return Err(format!(
            "the kit holds no skill directories: {}",
            kit.display()
        ));
    }
    let owner = owner.ok_or_else(|| "the kit holds no skill manifests.")?;
    // The revision is a content address over the whole verified inventory.
    let mut inventory: BTreeMap<String, String> = BTreeMap::new();
    inventory.insert(LICENSE.to_string(), license_sha.clone());
    inventory.insert(NOTICES.to_string(), notices_sha);
    for skill in skills.values() {
        for (rel, hash) in &skill.files {
            inventory.insert(rel.clone(), hash.clone());
        }
    }
    let revision = kit_revision(&owner, &license_id, &inventory);
    let mut documents = Vec::new();
    for (name, skill) in &skills {
        documents.push(json!({
            "target": TARGET,
            "kind": "procedure",
            "title": skill.name,
            "body": skill.text,
            "source": format!("{owner}/{name}/{SKILL}"),
            "revision": revision,
        }));
    }
    // The SDK surface: trusted programs answer for their own flags.
    let mut programs = serde_json::Map::new();
    let mut available = 0usize;
    for program in KNOWN_PROGRAMS {
        let surface = match probe_program(sdk_bin, program)? {
            Some(text) => {
                available += 1;
                json!({
                    "available": true,
                    "flags": documented_flags(&text).into_iter().collect::<Vec<_>>(),
                    "short_flags": documented_short_flags(&text).into_iter().collect::<Vec<_>>(),
                    "subcommands": documented_subcommands(&text).into_iter().collect::<Vec<_>>(),
                })
            }
            None => json!({"available": false, "flags": [], "short_flags": [], "subcommands": []}),
        };
        programs.insert(program.to_string(), surface);
    }
    if available == 0 {
        return Err(format!(
            "no hrx-loom CLI program is installed under {}",
            sdk_bin.display()
        ));
    }
    Ok(json!({
        "revision": revision,
        "license": {"id": license_id, "sha256": license_sha},
        "source": {
            "owner": owner,
            "kit": kit.display().to_string(),
            "skills": skills.keys().collect::<Vec<_>>(),
        },
        "files": inventory
            .iter()
            .map(|(path, hash)| json!({"path": path, "sha256": hash}))
            .collect::<Vec<_>>(),
        "sdk": {
            "name": "hrx-loom",
            "version": version,
            "bin": sdk_bin.display().to_string(),
            "programs": programs,
        },
        "documents": documents,
    }))
}

/// Check one command against the SDK capability record inside a kit snapshot.
/// Fails closed on unsupported programs, flags and incompatible commands.
pub fn check_command(kit_snapshot: &Value, argv: &[String]) -> Result<(), String> {
    let sdk = &kit_snapshot["sdk"];
    let programs = sdk["programs"]
        .as_object()
        .ok_or("the kit snapshot carries no SDK capability record.")?;
    let version = sdk["version"].as_str().unwrap_or("unknown");
    let Some(first) = argv.first() else {
        return Err("empty command.".into());
    };
    if first.is_empty() {
        return Err("empty command.".into());
    }
    let Some(program_name) = Path::new(first).file_name().and_then(|s| s.to_str()) else {
        return Err(format!("invalid program path {first:?}."));
    };
    let program = programs.get(program_name).ok_or_else(|| {
        format!("unsupported program {program_name:?}: it is not part of the hrx-loom CLI surface.")
    })?;
    if program["available"].as_bool() != Some(true) {
        return Err(format!(
            "unsupported program {program_name:?}: the installed hrx-loom {version} does not provide it."
        ));
    }
    // Arguments are checked against the surface of `checked_as`, which starts
    // as the named program and switches for the sandbox pass-through.
    let mut checked_as = program_name;
    let mut seen_positional = false;
    for arg in &argv[1..] {
        if arg.is_empty() || arg.contains('\0') {
            return Err("command arguments must be non-empty and free of NUL.".into());
        }
        if arg == "--" {
            if checked_as == SANDBOX {
                let forward = programs.get(SANDBOX_FORWARD).ok_or_else(|| {
                    format!(
                        "{SANDBOX} forwards arguments to {SANDBOX_FORWARD}, which the snapshot does not record."
                    )
                })?;
                if forward["available"].as_bool() != Some(true) {
                    return Err(format!(
                        "{SANDBOX} forwards arguments to {SANDBOX_FORWARD}, which the installed hrx-loom {version} does not provide."
                    ));
                }
                checked_as = SANDBOX_FORWARD;
            } else {
                // Every remaining argument is a positional value; no flag of
                // this program follows the separator.
                break;
            }
            continue;
        }
        let entry = &programs[checked_as];
        if let Some(long) = arg.strip_prefix("--") {
            let head = long.split('=').next().unwrap_or(long);
            if head.is_empty() {
                return Err(format!("malformed flag {arg:?}."));
            }
            // A flagfile smuggles unchecked arguments into a verified command.
            if head == "flagfile" {
                return Err(
                    "--flagfile is not allowed in a checked command: the file content cannot be verified offline.".into()
                );
            }
            if !lists(entry, "flags", head) {
                return Err(format!(
                    "unsupported flag --{head} for {checked_as}: it is not documented by the installed hrx-loom {version}."
                ));
            }
        } else if arg.len() > 1 && arg.starts_with('-') {
            let short = arg.as_bytes()[1];
            if !short.is_ascii_alphabetic() {
                return Err(format!("malformed short flag {arg:?}."));
            }
            if arg.len() != 2 {
                return Err(format!(
                    "grouped short options and attached values are not part of the recorded {checked_as} surface."
                ));
            }
            if !lists(entry, "short_flags", &format!("-{}", short as char)) {
                return Err(format!(
                    "unsupported short flag -{} for {checked_as}.",
                    short as char
                ));
            }
        } else {
            // A positional value, including the "-" stdin convention.
            if !seen_positional {
                seen_positional = true;
                if let Some(subs) = entry["subcommands"].as_array() {
                    if !subs.is_empty() && !subs.iter().any(|s| s == arg) {
                        return Err(format!(
                            "unsupported subcommand {arg:?} for {checked_as}: expected one of {}.",
                            join_list(subs)
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn lists(entry: &Value, key: &str, value: &str) -> bool {
    entry[key]
        .as_array()
        .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(value)))
}

fn join_list(items: &[Value]) -> String {
    items
        .iter()
        .filter_map(|item| item.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

fn license_identifier(text: &str) -> Result<String, String> {
    for line in text.lines() {
        let line = str_trim_eol(line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with("MIT") {
            return Ok("MIT".into());
        }
        break;
    }
    Err("unsupported kit license: the kit LICENSE must state the MIT license first.".into())
}

fn kit_revision(owner: &str, license_id: &str, inventory: &BTreeMap<String, String>) -> String {
    // serde_json object keys are sorted, so the encoding is deterministic and
    // the revision depends only on the verified content and its provenance.
    let canonical = json!({
        "files": inventory,
        "license": license_id,
        "owner": owner,
    });
    sha_hex(canonical.to_string().as_bytes())
}

fn ingest_skill(kit: &Path, name: &str, owner: &mut Option<String>) -> Result<Skill, String> {
    let dir = kit.join(name);
    let manifest_path = dir.join(MANIFEST);
    let manifest: Value = serde_json::from_slice(&read_file(&manifest_path)?)
        .map_err(|e| format!("{name}: the install manifest is not valid JSON: {e}"))?;
    let skill_owner = manifest["owner"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| format!("{name}: the install manifest has no owner."))?;
    if let Some(existing) = owner.as_ref() {
        if existing.as_str() != skill_owner {
            return Err(format!(
                "{name}: the install manifest owner {skill_owner:?} does not match the kit owner {existing:?}."
            ));
        }
    } else {
        owner.insert(skill_owner.to_string());
    }
    let listed = manifest["files"]
        .as_object()
        .ok_or_else(|| format!("{name}: the install manifest has no files map."))?;
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    for (rel, hash) in listed {
        let rel = rel.as_str();
        let hash = hash
            .as_str()
            .ok_or_else(|| format!("{name}: the manifest hash for {rel} is not a string."))?;
        if !is_plain_relative(rel) {
            return Err(format!(
                "{name}: the manifest path {rel:?} is not a plain relative path."
            ));
        }
        if !is_sha256(hash) {
            return Err(format!(
                "{name}: the manifest hash for {rel} is not SHA-256 hex."
            ));
        }
        let actual = file_sha256(&dir.join(rel))
            .map_err(|e| format!("{name}: the manifest lists {rel} but it cannot be read: {e}"))?;
        if !actual.eq_ignore_ascii_case(hash) {
            return Err(format!(
                "{name}: {rel} does not match its install manifest hash."
            ));
        }
        files.insert(format!("{name}/{rel}"), actual.to_ascii_lowercase());
    }
    // A skill folder holds exactly the files its manifest lists. Python runtime
    // artifacts are excluded: they are not part of the vendored kit.
    let mut found = Vec::new();
    walk_files(&dir, "", &mut found)?;
    found.sort();
    for rel in &found {
        if rel == MANIFEST
            || rel.split('/').any(|part| part == "__pycache__")
            || rel.ends_with(".pyc")
        {
            continue;
        }
        if !listed.contains_key(rel.as_str()) {
            return Err(format!(
                "{name}: untracked kit file {rel}; the install manifest does not list it."
            ));
        }
    }
    let text = String::from_utf8(read_file(&dir.join(SKILL))?)
        .map_err(|_| format!("{name}: SKILL.md is not valid UTF-8."))?;
    let front = frontmatter_name(&text, name)?;
    Ok(Skill {
        name: front,
        text,
        files,
    })
}

fn file_sha256(path: &Path) -> Result<String, String> {
    Ok(sha_hex(&read_file(path)?))
}

fn walk_files(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<(), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    let mut names: Vec<String> = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    for name in names {
        let rel = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        let path = dir.join(&name);
        if path.is_dir() {
            walk_files(&path, &rel, out)?;
        } else {
            out.push(rel);
        }
    }
    Ok(())
}

/// The skill name comes from its SKILL.md frontmatter and must match the
/// skill folder, so a document can never cite another skill.
fn frontmatter_name(text: &str, skill: &str) -> Result<String, String> {
    let mut lines = text.lines();
    if lines.next().map(str_trim_eol) != Some("---") {
        return Err(format!(
            "{skill}: SKILL.md must open with a --- frontmatter block."
        ));
    }
    let mut name: Option<String> = None;
    let mut closed = false;
    for line in lines.take(500) {
        let line = str_trim_eol(line);
        if line == "---" {
            closed = true;
            break;
        }
        if let Some(rest) = line.strip_prefix("name:") {
            if name.is_some() {
                return Err(format!("{skill}: the SKILL.md frontmatter repeats name:"));
            }
            let value = rest.trim();
            if value.is_empty() || value.contains('\0') {
                return Err(format!("{skill}: the SKILL.md frontmatter name is empty."));
            }
            name = Some(value.to_string());
        }
    }
    if !closed {
        return Err(format!(
            "{skill}: the SKILL.md frontmatter block is not closed."
        ));
    }
    let name =
        name.ok_or_else(|| format!("{skill}: the SKILL.md frontmatter has no name: field."))?;
    if name != skill {
        return Err(format!(
            "{skill}: the SKILL.md frontmatter name {name:?} does not match its skill folder."
        ));
    }
    Ok(name)
}

/// The installed version comes only from the distribution metadata beside the
/// bin directory; an ambiguous or missing installation fails closed.
fn installed_sdk_version(sdk_bin: &Path) -> Result<String, String> {
    let lib = sdk_bin
        .parent()
        .ok_or_else(|| format!("the SDK bin path has no parent: {}", sdk_bin.display()))?
        .join("lib");
    let python = std::fs::read_dir(&lib).map_err(|e| {
        format!(
            "cannot determine the installed hrx-loom version: {} is unreadable ({e})",
            lib.display()
        )
    })?;
    let mut found: Option<String> = None;
    for entry in python {
        let entry =
            entry.map_err(|e| format!("cannot determine the installed hrx-loom version: {e}"))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("python") {
            continue;
        }
        let site = entry.path().join("site-packages");
        let Ok(distros) = std::fs::read_dir(&site) else {
            continue;
        };
        for distro in distros {
            let distro = distro
                .map_err(|e| format!("cannot determine the installed hrx-loom version: {e}"))?;
            let dname = distro.file_name().to_string_lossy().into_owned();
            if !(dname.starts_with("hrx_loom-") && dname.ends_with(".dist-info")) {
                continue;
            }
            let metadata = distro.path().join("METADATA");
            let text = String::from_utf8(read_file(&metadata)?).map_err(|_| {
                format!(
                    "the hrx-loom metadata {} is not valid UTF-8.",
                    metadata.display()
                )
            })?;
            let version = metadata_version(&text)?;
            if found.is_some() {
                return Err(
                    "ambiguous hrx-loom installation: more than one version is installed.".into(),
                );
            }
            found = Some(version);
        }
    }
    found.ok_or_else(|| {
        format!(
            "cannot determine the installed hrx-loom version under {}.",
            lib.display()
        )
    })
}

fn metadata_version(text: &str) -> Result<String, String> {
    let mut name: Option<&str> = None;
    let mut version: Option<&str> = None;
    for line in text.lines() {
        if line.trim().is_empty() {
            break;
        }
        if let Some(rest) = line.strip_prefix("Name:") {
            name = Some(rest.trim());
        }
        if let Some(rest) = line.strip_prefix("Version:") {
            version = Some(rest.trim());
        }
    }
    if name.map(str::to_ascii_lowercase).as_deref() != Some("hrx-loom") {
        return Err("the installed distribution is not hrx-loom.".into());
    }
    let version = version
        .filter(|v| {
            !v.is_empty()
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'+' || b == b'-')
        })
        .ok_or("the installed hrx-loom metadata carries no valid Version.")?;
    Ok(version.to_string())
}

/// The help surface of one program: `Some` text when the program is installed,
/// `None` when it is absent. A live executable answers first (full surface via
/// `--help=all`, then plain `--help`); a `<program>.help` capture file is the
/// offline fixture of the same data.
fn probe_program(sdk_bin: &Path, program: &str) -> Result<Option<String>, String> {
    let exe = sdk_bin.join(program);
    let exists = match std::fs::symlink_metadata(&exe) {
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(format!("cannot inspect {}: {e}", exe.display())),
    };
    if exists {
        if !exe.is_file() {
            return Err(format!(
                "{} is not a regular file; point sdk_bin at the SDK bin directory.",
                exe.display()
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&exe)
                .map_err(|e| format!("cannot inspect {}: {e}", exe.display()))?
                .permissions()
                .mode();
            if mode & 0o111 == 0 {
                return Err(format!(
                    "{} is not executable; point sdk_bin at the SDK bin directory.",
                    exe.display()
                ));
            }
        }
        for mode in ["--help=all", "--help"] {
            if let Some(text) = run_help(&exe, mode) {
                return Ok(Some(text));
            }
        }
        return Err(format!(
            "{program} reports no help text; it cannot contribute a capability surface."
        ));
    }
    let capture = sdk_bin.join(format!("{program}.help"));
    if capture.is_file() {
        let text = String::from_utf8(read_file(&capture)?)
            .map_err(|_| format!("the captured help for {program} is not valid UTF-8."))?;
        if text.trim().is_empty() {
            return Err(format!("the captured help for {program} is empty."));
        }
        return Ok(Some(text));
    }
    Ok(None)
}

const HELP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

fn run_help(exe: &Path, mode: &str) -> Option<String> {
    run_help_within(exe, mode, HELP_TIMEOUT)
}

fn run_help_within(exe: &Path, mode: &str, limit: std::time::Duration) -> Option<String> {
    let mut command = Command::new(exe);
    command.arg(mode).env_clear().env("PATH", "/usr/bin:/bin");
    let output =
        crate::experiments::process::bounded_output(command, 4 * 1024 * 1024, limit).ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// Long flags documented anywhere in the help text, including the commented
/// `# --name` entries and usage lines of the C tooling format.
fn documented_flags(text: &str) -> BTreeSet<String> {
    let mut flags = BTreeSet::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] != b'-' || bytes[i + 1] != b'-' {
            i += 1;
            continue;
        }
        let mut j = i + 2;
        let mut name = String::new();
        while j < bytes.len()
            && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_' || bytes[j] == b'-')
        {
            name.push(bytes[j] as char);
            j += 1;
        }
        if name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic()) {
            flags.insert(name);
        }
        i = j.max(i + 2);
    }
    flags
}

/// Short flags of the Python tooling format, read only from `options:` entry
/// lines so prose never widens the surface.
fn documented_short_flags(text: &str) -> BTreeSet<String> {
    let mut shorts = BTreeSet::new();
    let mut in_options = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "options:" {
            in_options = true;
            continue;
        }
        if trimmed == "positional arguments:" || trimmed.to_ascii_lowercase().starts_with("usage:")
        {
            in_options = false;
            continue;
        }
        if !in_options {
            continue;
        }
        let rest = line.trim_start();
        if !rest.starts_with('-') {
            continue;
        }
        match rest.as_bytes().get(1) {
            Some(b) if b.is_ascii_alphabetic() => {
                shorts.insert(format!("-{}", *b as char));
            }
            _ => {}
        }
    }
    shorts
}

/// Subcommand choices of a usage line, ignoring bracketed option groups.
fn documented_subcommands(text: &str) -> BTreeSet<String> {
    let mut subs = BTreeSet::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if !trimmed.to_ascii_lowercase().starts_with("usage:") {
            continue;
        }
        let usage = strip_bracketed(&trimmed["usage:".len()..], '[', ']');
        let mut rest = usage.as_str();
        while let Some(start) = rest.find('{') {
            let Some(relative) = rest[start..].find('}') else {
                break;
            };
            let group = &rest[start + 1..start + relative];
            rest = &rest[start + relative + 1..];
            let names: Option<Vec<&str>> = group
                .split(',')
                .map(|name| {
                    let name = name.trim();
                    if !name.is_empty()
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    {
                        Some(name)
                    } else {
                        None
                    }
                })
                .collect();
            if let Some(names) = names {
                for name in names {
                    subs.insert(name.to_string());
                }
            }
        }
    }
    subs
}

fn strip_bracketed(text: &str, open: char, close: char) -> String {
    let mut out = text.to_string();
    loop {
        let Some(start) = out.find(open) else {
            return out;
        };
        let Some(relative) = out[start + open.len_utf8()..].find(close) else {
            return out;
        };
        let end = start + open.len_utf8() + relative;
        out = format!("{}{}", &out[..start], &out[end + close.len_utf8()..]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_help_program_gets_no_controller_environment() {
        let dir = crate::types::scratch_root().join(format!("help-env-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("loom-run");
        assert!(Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s\\n' '#!/bin/sh' 'env' > \"$1\" && chmod 700 \"$1\"",
                "sh"
            ])
            .arg(&exe)
            .status()
            .unwrap()
            .success());
        let seen = run_help(&exe, "--help").unwrap();
        assert!(!seen.contains("CARGO_MANIFEST_DIR"), "{seen}");
    }

    #[cfg(unix)]
    #[test]
    fn a_hanging_help_program_is_stopped_at_the_limit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::types::scratch_root().join(format!("help-hang-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("loom-run");
        // A child writes the program, so no write descriptor of this process
        // can make the execution fail with ETXTBSY.
        assert!(Command::new("/bin/sh")
            .args([
                "-c",
                "printf '%s\\n' '#!/bin/sh' 'echo $$ > \"$0.pid\"' 'exec sleep 60' > \"$1\"",
                "sh"
            ])
            .arg(&exe)
            .status()
            .unwrap()
            .success());
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
        let start = std::time::Instant::now();
        assert_eq!(
            run_help_within(&exe, "--help", std::time::Duration::from_secs(2)),
            None
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(30));
        let pid = std::fs::read_to_string(dir.join("loom-run.pid")).unwrap();
        assert!(!Path::new("/proc").join(pid.trim()).exists(), "not killed");
    }
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    /// A scratch directory under TMPDIR that removes itself after the test.
    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let mut path = std::env::temp_dir();
            path.push(format!(
                "entropy-skills-{}-{}-{}",
                tag,
                std::process::id(),
                n
            ));
            std::fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: impl AsRef<Path>, content: &str) {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }

    fn sha(content: &str) -> String {
        Sha256::digest(content.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    const LICENSE_TEXT: &str = "MIT License\n\nCopyright (c) 2026 Test contributors\n";
    const NOTICES_TEXT: &str = "# Third-party material\n\n- nothing\n";
    const ALPHA_MD: &str =
        "---\nname: alpha\ndescription: Test skill alpha.\n---\n\n# Alpha\n\nRun loom-run on the test target.\n";
    const BETA_MD: &str = "---\nname: beta\ndescription: Test skill beta.\n---\n\n# Beta\n";

    fn alpha_sh(sentinel: &Path) -> String {
        format!("#!/bin/sh\ntouch {}\n", sentinel.display())
    }

    /// A two-skill kit: `alpha` carries a listed script that touches a sentinel
    /// file if anything ever executes it, plus a `__pycache__` artifact that
    /// verification must ignore; `beta` is minimal. Each install manifest is
    /// skill-local, like the real kit's.
    fn build_kit(root: &Path) {
        write(root.join(LICENSE), LICENSE_TEXT);
        write(root.join(NOTICES), NOTICES_TEXT);
        let alpha_script = alpha_sh(&root.join("KIT-RUN"));
        write(root.join("alpha/SKILL.md"), ALPHA_MD);
        write(root.join("alpha/run.sh"), &alpha_script);
        write(
            root.join("alpha").join(MANIFEST),
            &json!({"owner": "test-owner/loom-skills", "files": {
                "SKILL.md": sha(ALPHA_MD),
                "run.sh": sha(&alpha_script),
            }})
            .to_string(),
        );
        write(root.join("beta/SKILL.md"), BETA_MD);
        write(
            root.join("beta").join(MANIFEST),
            &json!({"owner": "test-owner/loom-skills", "files": {
                "SKILL.md": sha(BETA_MD),
            }})
            .to_string(),
        );
        // Runtime artifacts that verification must ignore.
        write(
            root.join("alpha/__pycache__/resolve.cpython-312.pyc"),
            "stale bytecode",
        );
    }

    const LOOM_RUN_HELP: &str = "\
# ============================================================================
# IREE: loom-run
# ============================================================================

Compiles and executes exactly one Loom kernel.

Usage:
  loom-run [file] --device=URI [--root=name]
  loom-run --agents_md

# ===----------------------------------------------------------------------===
# Flags in loom/src/loom/tooling/input/flags.c
# ===----------------------------------------------------------------------===

# Source input format. Empty selects from each filename.
--input-format=\"\"

# Options for an input provider.
# --input-options=...

# ===----------------------------------------------------------------------===
# Flags in loom/src/loom/tools/loom-run/main.c
# ===----------------------------------------------------------------------===

# Optional compiler target.
--target=\"\"

# Kernel root symbol.
--root=\"\"

# ===----------------------------------------------------------------------===
# Flags in runtime/src/iree/base/tooling/flags.c
# ===----------------------------------------------------------------------===

# Displays command line usage information.
# --help[=all]

# Parses a newline-separated list of flags from a file.
# --flagfile=[path]
";

    const LOOM_COMPILE_REPORT_HELP: &str = "\
usage: loom-compile-report [-h] [--agents_md] {show,diff,suggest} ...

Renders and compares ephemeral version-zero Loom compile reports.

positional arguments:
  {show,diff,suggest}
    show               Renders emitted artifact facts.
    diff               Compares reports under a strict identity contract.

options:
  -h, --help           show this help message and exit
  --agents_md          Print a compact Markdown workflow and exit.
";

    const LOOM_SERVE_HELP: &str = "\
# Flags in loom/src/loom/tools/loom-serve/main.c
# ===--
# One model card to serve.
# --model=...

# The listen address.
# --listen=...
";

    const LOOM_SERVE_SANDBOX_HELP: &str = "\
Usage: loom-serve-sandbox [sandbox options] -- [loom-serve arguments]

  --socket-dir=DIR       Private socket directory (required).
  --gpu=all|RENDER_NODE  Expose all AMD GPUs.
  --help                 Show this help.
";

    /// A captured-help SDK fixture: `sdk/bin` holds `<program>.help` captures
    /// and `sdk/lib` the distribution metadata that pins the version.
    fn build_sdk(root: &Path) {
        write(root.join("bin/loom-run.help"), LOOM_RUN_HELP);
        write(
            root.join("bin/loom-compile-report.help"),
            LOOM_COMPILE_REPORT_HELP,
        );
        write(root.join("bin/loom-serve.help"), LOOM_SERVE_HELP);
        write(
            root.join("bin/loom-serve-sandbox.help"),
            LOOM_SERVE_SANDBOX_HELP,
        );
        write(
            root.join("lib/python3.12/site-packages/hrx_loom-0.7.7.dist-info/METADATA"),
            "Metadata-Version: 2.1\nName: hrx-loom\nVersion: 0.7.7\n",
        );
    }

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    fn ok_ingest(kit: &Path, sdk_bin: &Path) -> Value {
        match ingest(kit, sdk_bin) {
            Ok(value) => value,
            Err(error) => panic!("ingest must succeed: {error}"),
        }
    }

    #[test]
    fn ingest_verifies_the_kit_and_never_executes_it() {
        let dir = TempDir::new("ingest-ok");
        let kit = dir.path().join("kit");
        let sdk = dir.path().join("sdk");
        build_kit(&kit);
        build_sdk(&sdk);
        let sdk_bin = sdk.join("bin");
        let snapshot = ok_ingest(&kit, &sdk_bin);
        // Provenance: license, owner and the version come from the sources.
        assert_eq!(snapshot["license"]["id"], "MIT");
        assert_eq!(snapshot["license"]["sha256"], sha(LICENSE_TEXT));
        assert_eq!(snapshot["source"]["owner"], "test-owner/loom-skills");
        assert_eq!(snapshot["sdk"]["name"], "hrx-loom");
        assert_eq!(snapshot["sdk"]["version"], "0.7.7");
        // The revision is a content address: stable across imports.
        let revision = snapshot["revision"].as_str().unwrap();
        assert_eq!(revision.len(), 64);
        assert!(revision
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        let again = ok_ingest(&kit, &sdk_bin);
        assert_eq!(again["revision"], snapshot["revision"]);
        assert_eq!(again, snapshot);
        // Every skill becomes one cited procedure document.
        let documents = snapshot["documents"].as_array().unwrap();
        assert_eq!(documents.len(), 2);
        for (index, doc) in documents.iter().enumerate() {
            assert_eq!(doc["target"], "gfx1151");
            assert_eq!(doc["kind"], "procedure");
            for key in ["title", "body", "source", "revision"] {
                let text = doc[key].as_str().unwrap_or("");
                assert!(!text.is_empty(), "document {index} {key} must not be empty");
            }
            assert_eq!(doc["revision"], snapshot["revision"]);
        }
        assert_eq!(documents[0]["title"], "alpha");
        assert_eq!(
            documents[0]["source"],
            "test-owner/loom-skills/alpha/SKILL.md"
        );
        assert!(documents[0]["body"]
            .as_str()
            .unwrap()
            .contains("Run loom-run on the test target."));
        // The file inventory hashes every verified source, including the kit
        // root provenance files.
        let files = snapshot["files"].as_array().unwrap();
        let find = |path: &str| {
            files
                .iter()
                .find(|entry| entry["path"] == path)
                .unwrap_or_else(|| panic!("the file inventory must list {path}"))
        };
        assert_eq!(find("alpha/SKILL.md")["sha256"], sha(ALPHA_MD));
        assert_eq!(find(LICENSE)["sha256"], sha(LICENSE_TEXT));
        assert_eq!(find(NOTICES)["sha256"], sha(NOTICES_TEXT));
        // Nothing in the kit was executed.
        assert!(!dir.path().join("KIT-RUN").exists());
    }

    #[test]
    fn ingest_rejects_a_tampered_kit_file() {
        let dir = TempDir::new("ingest-tampered");
        let kit = dir.path().join("kit");
        let sdk = dir.path().join("sdk");
        build_kit(&kit);
        build_sdk(&sdk);
        write(
            &kit.join("alpha/SKILL.md"),
            "---\nname: alpha\ndescription: Tampered.\n---\n",
        );
        let error = ingest(&kit, &sdk.join("bin"))
            .err()
            .unwrap_or_else(|| panic!("a tampered kit must not import"));
        assert!(
            error.contains("manifest") && error.contains("SKILL.md"),
            "the error must name the tampered file: {error}"
        );
    }

    #[test]
    fn ingest_rejects_untracked_kit_files() {
        let dir = TempDir::new("ingest-untracked");
        let kit = dir.path().join("kit");
        let sdk = dir.path().join("sdk");
        build_kit(&kit);
        build_sdk(&sdk);
        // __pycache__ artifacts are runtime noise and must not block import.
        ok_ingest(&kit, &sdk.join("bin"));
        write(&kit.join("alpha/extra.txt"), "untracked");
        let error = ingest(&kit, &sdk.join("bin"))
            .err()
            .unwrap_or_else(|| panic!("untracked kit files must not import"));
        assert!(
            error.contains("untracked") && error.contains("extra.txt"),
            "the error must name the untracked file: {error}"
        );
    }

    #[test]
    fn ingest_rejects_a_kit_without_its_provenance_files() {
        let dir = TempDir::new("ingest-no-license");
        let kit = dir.path().join("kit");
        let sdk = dir.path().join("sdk");
        build_kit(&kit);
        build_sdk(&sdk);
        std::fs::remove_file(kit.join(LICENSE)).unwrap();
        let error = ingest(&kit, &sdk.join("bin"))
            .err()
            .unwrap_or_else(|| panic!("a kit without its LICENSE must not import"));
        assert!(
            error.contains(LICENSE),
            "the error must name the file: {error}"
        );
        build_kit(&kit);
        std::fs::remove_file(kit.join(NOTICES)).unwrap();
        let error = ingest(&kit, &sdk.join("bin"))
            .err()
            .unwrap_or_else(|| panic!("a kit without its notices must not import"));
        assert!(
            error.contains(NOTICES),
            "the error must name the file: {error}"
        );
    }

    #[test]
    fn ingest_rejects_a_skill_that_mislabels_itself() {
        let dir = TempDir::new("ingest-frontmatter");
        let kit = dir.path().join("kit");
        let sdk = dir.path().join("sdk");
        build_kit(&kit);
        build_sdk(&sdk);
        let md = "---\nname: delta\ndescription: Wrong name.\n---\n\n# Delta\n";
        write(&kit.join("beta/SKILL.md"), md);
        // The manifest still carries the old hash; rewrite beta honestly so
        // the failure is the frontmatter mismatch, not the hash check.
        write(
            &kit.join("beta").join(MANIFEST),
            &json!({"owner": "test-owner/loom-skills", "files": {
                "SKILL.md": sha(md),
            }})
            .to_string(),
        );
        let error = ingest(&kit, &sdk.join("bin"))
            .err()
            .unwrap_or_else(|| panic!("a mislabeled skill must not import"));
        assert!(
            error.contains("beta") && error.contains("frontmatter"),
            "the error must explain the mismatch: {error}"
        );
    }

    #[test]
    fn ingest_requires_the_installed_sdk_metadata() {
        let dir = TempDir::new("ingest-no-version");
        let kit = dir.path().join("kit");
        let sdk = dir.path().join("sdk");
        build_kit(&kit);
        build_sdk(&sdk);
        std::fs::remove_dir_all(sdk.join("lib")).unwrap();
        let error = ingest(&kit, &sdk.join("bin"))
            .err()
            .unwrap_or_else(|| panic!("an SDK without version metadata must not import"));
        assert!(
            error.contains("version"),
            "the error must explain the missing metadata: {error}"
        );
        // An SDK that provides no known program at all is not an SDK. The
        // empty bin still sits beside valid version metadata.
        build_sdk(&sdk);
        let empty = sdk.join("empty-bin");
        std::fs::create_dir_all(&empty).unwrap();
        let error = ingest(&kit, &empty)
            .err()
            .unwrap_or_else(|| panic!("an SDK without programs must not import"));
        assert!(
            error.contains("program"),
            "the error must explain the empty surface: {error}"
        );
    }

    #[test]
    fn check_command_accepts_documented_commands() {
        let dir = TempDir::new("check-ok");
        let kit = dir.path().join("kit");
        let sdk = dir.path().join("sdk");
        build_kit(&kit);
        build_sdk(&sdk);
        let snapshot = ok_ingest(&kit, &sdk.join("bin"));
        let ok = |argv: &[&str]| {
            check_command(&snapshot, &strings(argv))
                .unwrap_or_else(|e| panic!("{argv:?} must be compatible: {e}"))
        };
        ok(&[
            "loom-run",
            "--target=amdgpu:gfx1151",
            "--root=@k",
            "kernel.loom",
        ]);
        ok(&["loom-run", "--input-format=", "--agents_md"]);
        ok(&["/opt/loom/.venv/bin/loom-run", "--help"]);
        ok(&["loom-run", "-"]);
        ok(&["loom-compile-report", "show", "--agents_md"]);
        ok(&["loom-compile-report", "diff"]);
        ok(&[
            "loom-serve-sandbox",
            "--socket-dir=/s",
            "--",
            "--model=/m.json",
        ]);
        ok(&["loom-serve", "--model=/m.json", "--listen=127.0.0.1:8211"]);
    }

    #[test]
    fn check_command_fails_closed() {
        let dir = TempDir::new("check-closed");
        let kit = dir.path().join("kit");
        let sdk = dir.path().join("sdk");
        build_kit(&kit);
        build_sdk(&sdk);
        let snapshot = ok_ingest(&kit, &sdk.join("bin"));
        let closed = |argv: &[&str], needle: &str| {
            let error = check_command(&snapshot, &strings(argv))
                .err()
                .unwrap_or_else(|| panic!("{argv:?} must be rejected"));
            assert!(
                error.contains(needle),
                "the error for {argv:?} must mention {needle:?}: {error}"
            );
        };
        // A flag the installed SDK does not document.
        closed(&["loom-run", "--no-such-flag=1"], "--no-such-flag");
        // A program outside the known hrx-loom surface.
        closed(&["loom-card", "--list"], "unsupported program");
        // Flagfile content cannot be verified offline.
        closed(&["loom-run", "--flagfile=extra.txt"], "flagfile");
        // A subcommand the installed program does not offer.
        closed(&["loom-compile-report", "sideways"], "sideways");
        // Pass-through arguments go to loom-serve, not to the launcher.
        closed(
            &["loom-serve-sandbox", "--socket-dir=/s", "--", "--nope"],
            "--nope",
        );
        closed(&["loom-serve-sandbox", "--nope"], "--nope");
        // Empty and malformed commands.
        closed(&[], "empty");
        closed(&[""], "empty");
        // A snapshot without a capability record.
        let error = check_command(&json!({}), &strings(&["loom-run"]))
            .err()
            .unwrap_or_else(|| panic!("a capability-less snapshot must be rejected"));
        assert!(
            error.contains("capability"),
            "the error must explain the missing record: {error}"
        );
        // A program the installed SDK does not provide.
        let mut snapshot = snapshot;
        snapshot["sdk"]["programs"]["loom-run"]["available"] = json!(false);
        let error = check_command(&snapshot, &strings(&["loom-run", "--target=x"]))
            .err()
            .unwrap_or_else(|| panic!("an unavailable program must be rejected"));
        assert!(
            error.contains("does not provide"),
            "the error must explain unavailability: {error}"
        );
    }

    /// Milestone evidence: import the real vendored kit against the captured
    /// `--help` data of the installed hrx-loom 0.3.0 SDK. Opt-in: set
    /// `ENTROPY_LOOM_KIT` to a `.opencode/skills` directory and
    /// `ENTROPY_LOOM_SDK_BIN` to a bin directory holding `<program>.help`
    /// captures (or the live SDK programs).
    #[test]
    #[ignore = "requires ENTROPY_LOOM_KIT and ENTROPY_LOOM_SDK_BIN"]
    fn the_verified_loom_kit_imports_against_the_installed_sdk() {
        let kit_path = std::env::var("ENTROPY_LOOM_KIT").expect("set ENTROPY_LOOM_KIT");
        let bin_path = std::env::var("ENTROPY_LOOM_SDK_BIN").expect("set ENTROPY_LOOM_SDK_BIN");
        let kit = Path::new(&kit_path);
        let sdk_bin = Path::new(&bin_path);
        let snapshot = ok_ingest(kit, sdk_bin);
        assert_eq!(snapshot["license"]["id"], "MIT");
        assert_eq!(snapshot["source"]["owner"], "loom-fun/loom-skills");
        assert_eq!(snapshot["sdk"]["name"], "hrx-loom");
        let version = snapshot["sdk"]["version"].as_str().unwrap();
        assert!(
            version.starts_with("0.3."),
            "the installed SDK must be a 0.3.x release, found {version}"
        );
        // Every skill folder becomes exactly one cited procedure document, and
        // every inventory hash matches the real file on disk.
        let mut skills: Vec<_> = std::fs::read_dir(kit)
            .unwrap()
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().into_string().unwrap())
            .collect();
        skills.sort();
        let documents = snapshot["documents"].as_array().unwrap();
        assert_eq!(documents.len(), skills.len());
        for (index, doc) in documents.iter().enumerate() {
            let skill = &skills[index];
            assert_eq!(doc["target"], "gfx1151");
            assert_eq!(doc["kind"], "procedure");
            assert_eq!(doc["title"], *skill);
            assert_eq!(
                doc["source"],
                format!("loom-fun/loom-skills/{skill}/SKILL.md")
            );
            for key in ["body", "revision"] {
                assert!(!doc[key].as_str().unwrap().is_empty());
            }
            let real = std::fs::read(kit.join(skill).join(SKILL)).unwrap();
            let entry = snapshot["files"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["path"] == format!("{skill}/SKILL.md"))
                .unwrap_or_else(|| panic!("the inventory must list {skill}/SKILL.md"));
            assert_eq!(entry["sha256"], sha_hex(&real));
        }
        // Real 0.3.0 commands from the kit pass.
        for argv in [
            strings(&[
                "loom-compile",
                "--target=amdgpu:gfx1201",
                "--format=amdgpu-hsaco",
            ]),
            strings(&["loom-fetch", "--offline", "--list"]),
            strings(&["loom-run", "--device=amdgpu"]),
            strings(&[
                "loom-serve",
                "--model=/m/model.json",
                "--listen=127.0.0.1:8211",
            ]),
            strings(&[
                "loom-serve-sandbox",
                "--socket-dir=/s",
                "--",
                "--model=/m/model.json",
            ]),
            strings(&["loom-opt", "kernel.loom", "--pass=canonicalize"]),
        ] {
            check_command(&snapshot, &argv)
                .unwrap_or_else(|e| panic!("{argv:?} must be compatible: {e}"));
        }
        // 0.2.0-era and wrong commands fail closed.
        for (argv, needle) in [
            (strings(&["loom-opt", "--version"]), "--version"),
            (strings(&["loom-card", "--list"]), "unsupported program"),
            (
                strings(&["loom-run", "--device=amdgpu", "--nope=1"]),
                "--nope",
            ),
            (strings(&["loom-compile-report", "sideways"]), "sideways"),
        ] {
            let error = check_command(&snapshot, &argv)
                .err()
                .unwrap_or_else(|| panic!("{argv:?} must be rejected"));
            assert!(
                error.contains(needle),
                "the error for {argv:?} must mention {needle:?}: {error}"
            );
        }
        eprintln!(
            "verified kit {} against captured hrx-loom {version} help: {} documents, {} files",
            kit_path,
            documents.len(),
            snapshot["files"].as_array().unwrap().len()
        );
    }

    fn sha_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
}
