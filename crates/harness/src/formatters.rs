//! Format candidate bytes in the worker sandbox, then let the workspace
//! commit the result. A command never needs write access to the source tree.

use crate::sandbox::{Mode, Network, Sandbox};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Settings {
    enabled: bool,
    overrides: BTreeMap<String, String>,
    disabled: BTreeSet<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            overrides: BTreeMap::new(),
            disabled: BTreeSet::new(),
        }
    }
}

impl Settings {
    pub fn updated(&self, patch: Value, partial: bool) -> Result<Self, String> {
        let patch = patch.as_object().ok_or("formatters must be an object")?;
        let mut value = serde_json::Map::new();
        if partial {
            value = serde_json::to_value(self)
                .map_err(|err| err.to_string())?
                .as_object()
                .cloned()
                .unwrap_or_default();
        }
        value.extend(patch.clone());
        let settings: Self =
            serde_json::from_value(Value::Object(value)).map_err(|err| err.to_string())?;
        for (ext, command) in &settings.overrides {
            if ext.trim_start_matches('.').is_empty() || split(command).is_none() {
                return Err(format!("invalid formatter override for {ext}"));
            }
        }
        Ok(settings)
    }
}

type Missing = HashSet<(String, String)>;

#[derive(Debug, Default)]
pub(crate) struct MissingNotices {
    sessions: Mutex<Missing>,
}

impl MissingNotices {
    fn first(&self, session: &str, program: &str) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert((session.to_string(), program.to_string()))
    }
}

#[derive(Debug)]
struct Command {
    args: Vec<String>,
    in_place: bool,
}

impl Command {
    fn builtin(program: &str, args: &[&str]) -> Self {
        Self {
            args: std::iter::once(program)
                .chain(args.iter().copied())
                .map(str::to_string)
                .collect(),
            in_place: false,
        }
    }

    fn name(&self) -> &str {
        self.args[0].rsplit('/').next().unwrap_or(&self.args[0])
    }
}

fn split(command: &str) -> Option<Vec<String>> {
    shlex::split(command).filter(|words| words.first().is_some_and(|word| !word.is_empty()))
}

const PRETTIER_CONFIG: &[&str] = &[
    ".prettierrc",
    ".prettierrc.json",
    ".prettierrc.json5",
    ".prettierrc.yml",
    ".prettierrc.yaml",
    ".prettierrc.toml",
    ".prettierrc.js",
    ".prettierrc.cjs",
    ".prettierrc.mjs",
    ".prettierrc.ts",
    ".prettierrc.cts",
    ".prettierrc.mts",
    "prettier.config.js",
    "prettier.config.cjs",
    "prettier.config.mjs",
    "prettier.config.ts",
    "prettier.config.cts",
    "prettier.config.mts",
];

const EXTENSIONS: &str = "rs go sh bash py pyi c cc cpp cxx h hh hpp hxx lua luau js mjs cjs jsx ts mts cts tsx json jsonc css scss less html vue svelte md mdx yaml yml graphql gql";

fn nearest(dirs: &[&Path], names: &[&str]) -> Option<PathBuf> {
    dirs.iter()
        .flat_map(|dir| names.iter().map(|name| dir.join(name)))
        .find(|path| path.is_file())
}

fn table(dirs: &[&Path], name: &str) -> Option<toml::Table> {
    let data = fs::read_to_string(nearest(dirs, &[name])?).ok()?;
    toml::from_str(&data).ok()
}

fn file_command(settings: &Settings, root: &Path, file: &Path) -> Option<Command> {
    if !settings.enabled {
        return None;
    }
    let extension = file.extension()?.to_str()?;
    let name = file.to_str()?;
    let absolute = root.join(file);
    let dirs: Vec<_> = absolute
        .parent()?
        .ancestors()
        .take_while(|dir| dir.starts_with(root))
        .collect();
    let command = if let Some(command) = settings
        .overrides
        .get(extension)
        .or_else(|| settings.overrides.get(&format!(".{extension}")))
    {
        Command {
            args: split(command)?,
            in_place: true,
        }
    } else {
        match extension {
            "rs" => {
                let manifest = table(&dirs, "Cargo.toml");
                let package = manifest.as_ref().and_then(|m| m.get("package"));
                let inherited = package
                    .and_then(|p| p.get("edition"))
                    .and_then(|edition| edition.get("workspace"))
                    .and_then(toml::Value::as_bool)
                    == Some(true);
                let workspace_edition = if inherited {
                    dirs.iter().find_map(|dir| {
                        table(&[*dir], "Cargo.toml")?
                            .get("workspace")?
                            .get("package")?
                            .get("edition")?
                            .as_str()
                            .map(str::to_string)
                    })
                } else {
                    None
                };
                let edition = package
                    .and_then(|p| p.get("edition"))
                    .and_then(toml::Value::as_str)
                    .or(workspace_edition.as_deref())
                    .unwrap_or(if manifest.is_some() { "2015" } else { "2021" });
                let mut command =
                    Command::builtin("rustfmt", &["--edition", edition, "--emit", "stdout"]);
                if let Some(config) = nearest(&dirs, &["rustfmt.toml", ".rustfmt.toml"]) {
                    command.args.extend([
                        "--config-path".into(),
                        config.to_string_lossy().into_owned(),
                    ]);
                }
                command
            }
            "go" => Command::builtin("gofmt", &[]),
            "sh" | "bash" => Command::builtin("shfmt", &["--filename", name]),
            "py" | "pyi" => {
                let pyproject = table(&dirs, "pyproject.toml");
                let tool = pyproject.as_ref().and_then(|p| p.get("tool"));
                if nearest(&dirs, &["ruff.toml", ".ruff.toml"]).is_some()
                    || tool.and_then(|t| t.get("ruff")).is_some()
                {
                    Command::builtin("ruff", &["format", "--stdin-filename", name, "-"])
                } else if tool.and_then(|t| t.get("black")).is_some() {
                    Command::builtin("black", &["--stdin-filename", name, "-"])
                } else {
                    return None;
                }
            }
            "c" | "cc" | "cpp" | "cxx" | "h" | "hh" | "hpp" | "hxx"
                if nearest(&dirs, &[".clang-format", "_clang-format"]).is_some() =>
            {
                Command::builtin("clang-format", &["--assume-filename", name])
            }
            "lua" | "luau" if nearest(&dirs, &["stylua.toml", ".stylua.toml"]).is_some() => {
                Command::builtin("stylua", &["--stdin-filepath", name, "-"])
            }
            "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "json" | "jsonc"
            | "css" | "scss" | "less" | "html" | "vue" | "svelte" | "md" | "mdx" | "yaml"
            | "yml" | "graphql" | "gql" => {
                let local = nearest(&dirs, &["node_modules/.bin/prettier"]);
                let config = nearest(&dirs, PRETTIER_CONFIG).is_some()
                    || dirs.iter().any(|dir| {
                        fs::read(dir.join("package.json"))
                            .ok()
                            .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
                            .is_some_and(|pkg| pkg.get("prettier").is_some())
                    });
                if local.is_none() && !config {
                    return None;
                }
                Command::builtin(
                    local
                        .as_deref()
                        .and_then(Path::to_str)
                        .unwrap_or("prettier"),
                    &["--stdin-filepath", name],
                )
            }
            _ => return None,
        }
    };
    (!settings.disabled.contains(command.name()) && !settings.disabled.contains(&command.args[0]))
        .then_some(command)
}

struct Staged(PathBuf);
impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

pub(crate) struct Formatter<'a> {
    pub settings: &'a Settings,
    pub sandbox: &'a Sandbox,
    pub root: &'a Path,
    pub notices: &'a MissingNotices,
    pub session: &'a str,
}

impl Formatter<'_> {
    /// For broad workspace commands track supported source files, not cache
    /// directories, symlinks, images, or controller data.
    pub fn snapshot(&self) -> HashMap<String, crate::types::Revision> {
        let mut revisions = HashMap::new();
        if !self.settings.enabled {
            return revisions;
        }
        let mut pending = vec![self.root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir() {
                    if !matches!(
                        entry.file_name().to_str(),
                        Some(
                            ".git"
                                | "target"
                                | "node_modules"
                                | ".venv"
                                | "__pycache__"
                                | ".entropy"
                        )
                    ) {
                        pending.push(path);
                    }
                } else if kind.is_file() {
                    let rel = path.strip_prefix(self.root).expect("workspace entry");
                    if let Some(rel) = rel
                        .to_str()
                        .filter(|rel| crate::policy::canonical_path(rel))
                        .filter(|_| {
                            rel.extension()
                                .and_then(|ext| ext.to_str())
                                .is_some_and(|ext| {
                                    EXTENSIONS.split_whitespace().any(|item| item == ext)
                                        || self.settings.overrides.contains_key(ext)
                                        || self.settings.overrides.contains_key(&format!(".{ext}"))
                                })
                        })
                    {
                        // Fingerprint sources even when no formatter matches yet:
                        // the command can create or remove a project configuration.
                        if let Ok(bytes) = fs::read(&path) {
                            revisions.insert(rel.to_string(), crate::types::revision_of(&bytes));
                        }
                    }
                }
            }
        }
        revisions
    }

    pub fn format(&self, path: &str, source: &str) -> (Option<String>, Option<String>) {
        let root = match self.root.canonicalize() {
            Ok(root) => root,
            Err(err) => return (None, Some(format!("formatter failed: {err}"))),
        };
        let file = Path::new(path);
        let Some(command) = file_command(self.settings, &root, file) else {
            return (None, None);
        };
        let name = command.name();
        match self.execute(&root, file, source, &command) {
            Ok(Some(text)) => (Some(text), Some(format!("formatted with {name}"))),
            Ok(None) if self.notices.first(self.session, &command.args[0]) => (
                None,
                Some(format!("formatter skipped: {name} is not installed")),
            ),
            Ok(None) => (None, None),
            Err(error) => (None, Some(format!("formatter failed: {name}: {error}"))),
        }
    }

    fn execute(
        &self,
        root: &Path,
        file: &Path,
        source: &str,
        command: &Command,
    ) -> Result<Option<String>, String> {
        // Overrides get a private copy, never the actual source file.
        // Built-ins read that copy from stdin so relative config discovery
        // uses the real filename, and their stdout is the replacement text.
        let parent = root.join(file.parent().expect("relative file"));
        if parent.canonicalize().ok().as_deref() != Some(parent.as_path()) {
            return Err("unsafe file parent".into());
        }
        let stage = Staged(parent.join(format!(
                ".entropy-format-{}.{}",
                uuid::Uuid::new_v4(),
                file.extension()
                    .and_then(|v| v.to_str())
                    .unwrap_or_default()
            )));
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&stage.0)
            .and_then(|mut f| f.write_all(source.as_bytes()))
            .map_err(|err| err.to_string())?;
        let mut sandbox = self.sandbox.clone();
        if sandbox.resource_permit.is_none() {
            // A managed shell tool may have prepared a non-build command.
            // Detect this formatter independently in that case.
            sandbox.resource_prepared = false;
        }
        sandbox.resources = sandbox
            .resources
            .take()
            .map(|scope| scope.for_command(&command.args));
        sandbox.settings.sandbox.mode = Mode::Required;
        sandbox.settings.sandbox.network = Network::None;
        let script = "mode=$1; file=$2; shift 2; \
            if ! command -v -- \"$1\" >/dev/null 2>&1; then \
                printf '%s\\n' ENTROPY_FORMATTER_NOT_FOUND >&2; exit 127; \
            fi; \
            if [ \"$mode\" = inplace ]; then exec /usr/bin/timeout -k 2 20 \"$@\" \"$file\"; fi; \
            exec /usr/bin/timeout -k 2 20 \"$@\" < \"$file\"";
        let mut args = vec![
            "-c",
            script,
            "entropy-format",
            if command.in_place {
                "inplace"
            } else {
                "stdout"
            },
            stage.0.to_str().ok_or("formatter path is not UTF-8")?,
        ];
        args.extend(command.args.iter().map(String::as_str));
        let writable = if command.in_place {
            std::slice::from_ref(&stage.0)
        } else {
            &[]
        };
        let observed = sandbox.run(root, "/bin/sh", &args, &[], Some(writable), "target")?;
        if let Some(reason) = observed.interrupted {
            return Err(reason.into());
        }
        let out = observed.output;
        let stderr = String::from_utf8_lossy(&out.stderr);
        if out.status.code() == Some(127) && stderr.trim() == "ENTROPY_FORMATTER_NOT_FOUND" {
            return Ok(None);
        }
        if !out.status.success() {
            let detail: String = stderr.trim().chars().take(1000).collect();
            return Err(format!(
                "{}: {}",
                out.status,
                crate::traces::TraceStore::redact(&detail)
            ));
        }
        let bytes = if command.in_place {
            fs::read(&stage.0).map_err(|err| err.to_string())?
        } else {
            out.stdout
        };
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|err| err.to_string())
    }
}
