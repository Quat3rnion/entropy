//! Discover file-backed slash commands on demand. Preview never expands a template.

use crate::agents::AgentDefinition;
use crate::chat_model::ChatEvent;
use crate::controller::Controller;
use crate::tool_permissions::{ApprovalState, ToolPermission};
use crate::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry};
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const TEMPLATE_LIMIT: usize = 128 * 1024;
const INCLUDE_LIMIT: usize = 32 * 1024;
const EXPANSION_LIMIT: usize = 256 * 1024;
const SHELL_LIMIT: usize = 8 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    Builtin,
    Project,
    Global,
}

#[derive(Serialize)]
pub(crate) struct Command {
    pub name: String,
    pub description: String,
    pub argument_hint: Option<String>,
    pub source: Source,
    pub path: Option<PathBuf>,
    pub agent: Option<String>,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
    #[serde(skip)]
    subtask: bool,
    #[serde(skip)]
    body: String,
}

impl Command {
    fn new(name: String, source: Source, path: Option<PathBuf>) -> Self {
        Self {
            name,
            description: String::new(),
            argument_hint: None,
            source,
            path,
            agent: None,
            model: None,
            conflict: None,
            subtask: false,
            body: String::new(),
        }
    }

    pub(crate) fn body(&self) -> Result<&str, String> {
        if let Some(error) = &self.conflict {
            return Err(error.clone());
        }
        Ok(&self.body)
    }

    pub(crate) fn expand(
        &self,
        args: &str,
        root: Option<&Path>,
        mut shell: impl FnMut(&str) -> Result<String, String>,
    ) -> Result<String, String> {
        let mut rest = self.body()?;
        let mut words = None;
        let mut output = String::new();
        let mut previous = None;
        while let Some(c) = rest.chars().next() {
            let suffix = &rest[c.len_utf8()..];
            let (value, consumed) = match c {
                '!' if suffix.starts_with('`') => {
                    let (command, _) = suffix[1..]
                        .split_once('`')
                        .ok_or("Unclosed shell directive; expected a closing backtick")?;
                    if command.trim().is_empty() {
                        return Err("Empty shell directive".into());
                    }
                    (truncate_shell(shell(command)?), command.len() + 3)
                }
                '@' if !previous.is_some_and(|ch: char| {
                    ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.')
                }) =>
                {
                    let end = suffix
                        .find(|ch: char| {
                            ch.is_whitespace()
                                || matches!(
                                    ch,
                                    '`' | '"'
                                        | '\''
                                        | '<'
                                        | '>'
                                        | '('
                                        | ')'
                                        | '['
                                        | ']'
                                        | '{'
                                        | '}'
                                )
                        })
                        .unwrap_or(suffix.len());
                    let path = suffix[..end].trim_end_matches(['.', ',', ';', '!', '?']);
                    if path.is_empty() {
                        ("@".into(), 1)
                    } else {
                        let root = root.ok_or("File includes require a project root")?;
                        let value = read_beneath(root, Path::new(path), INCLUDE_LIMIT, false)
                            .map_err(|err| {
                                format!("Cannot include {path} from the project root: {err}")
                            })?;
                        (value, path.len() + 1)
                    }
                }
                '$' => {
                    let end = suffix
                        .find(|ch: char| !(ch.is_ascii_alphanumeric() || ch == '_'))
                        .unwrap_or(suffix.len());
                    match &suffix[..end] {
                        "ARGUMENTS" => (args.to_owned(), 1 + end),
                        arg if arg.len() == 1 && matches!(arg.as_bytes()[0], b'1'..=b'9') => {
                            if words.is_none() {
                                words = Some(
                                    shlex::split(args)
                                        .ok_or("Invalid quotes or escapes in command arguments")?,
                                );
                            }
                            let index = (arg.as_bytes()[0] - b'1') as usize;
                            let value = words
                                .as_ref()
                                .and_then(|parts| parts.get(index))
                                .cloned()
                                .unwrap_or_default();
                            (value, 2)
                        }
                        _ => ("$".into(), 1),
                    }
                }
                _ => {
                    if output.len() + c.len_utf8() > EXPANSION_LIMIT {
                        return Err("Command expansion exceeds 256 KiB".into());
                    }
                    output.push(c);
                    previous = Some(c);
                    rest = suffix;
                    continue;
                }
            };
            if output.len() + value.len() > EXPANSION_LIMIT {
                return Err("Command expansion exceeds 256 KiB".into());
            }
            output.push_str(&value);
            previous = rest[..consumed].chars().next_back();
            rest = &rest[consumed..];
        }
        Ok(output)
    }

    fn parse(&mut self, text: String) -> Result<(), String> {
        let mut lines = text.split_inclusive('\n');
        if !lines.next().is_some_and(delimiter) {
            self.body = text;
            return Ok(());
        }
        let mut offset = text.find('\n').ok_or("Unclosed command frontmatter")? + 1;
        let mut keys = HashSet::new();
        for line in lines {
            offset += line.len();
            if delimiter(line) {
                self.body = text[offset..].to_owned();
                return Ok(());
            }
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (key, value) = line
                .split_once(':')
                .ok_or("Expected a frontmatter key: value")?;
            if !keys.insert(key) {
                return Err(format!("Duplicate frontmatter key: {key}"));
            }
            let value = value.trim();
            match key {
                "subtask" => {
                    self.subtask = value.parse().map_err(|_| "subtask must be true or false")?
                }
                "description" => self.description = scalar(value)?,
                "argument-hint" => self.argument_hint = Some(scalar(value)?),
                "agent" => self.agent = Some(scalar(value)?),
                "model" => self.model = Some(scalar(value)?),
                _ => return Err(format!("Unknown frontmatter key: {key}")),
            }
        }
        Err("Unclosed command frontmatter".into())
    }
}

fn delimiter(line: &str) -> bool {
    line.trim_end_matches(['\r', '\n']) == "---"
}

fn scalar(value: &str) -> Result<String, String> {
    if value.starts_with('"') {
        return serde_json::from_str(value)
            .map_err(|_| "Invalid double-quoted frontmatter value".into());
    }
    if let Some(quoted) = value.strip_prefix('\'') {
        let inner = quoted
            .strip_suffix('\'')
            .ok_or("Unclosed single-quoted frontmatter value")?;
        let unquoted = inner.replace("''", "'");
        if unquoted.replace('\'', "''") != inner {
            return Err("Invalid single-quoted frontmatter value".into());
        }
        return Ok(unquoted);
    }
    Ok(value.to_owned())
}

pub(crate) fn invocation<'a>(
    controller: &Controller,
    project: &str,
    input: &'a str,
) -> Result<Option<(Command, &'a str)>, String> {
    let input = input.trim_start();
    if !input.starts_with('/') {
        return Ok(None);
    }
    let (name, args) = input.split_once(char::is_whitespace).unwrap_or((input, ""));
    if crate::slash_commands::catalog()
        .iter()
        .any(|(builtin, _)| *builtin == name)
    {
        return Ok(None);
    }
    Ok(list(controller, Some(project))?
        .into_iter()
        .find(|entry| entry.name == name)
        .map(|entry| (entry, args.trim_start())))
}

pub(crate) fn list(controller: &Controller, project: Option<&str>) -> Result<Vec<Command>, String> {
    let mut project_commands = BTreeMap::new();
    if let Some(project) = project {
        if let Some(root) = project_root(controller, project)? {
            discover(
                &root,
                ".entropy/commands",
                Source::Project,
                &mut project_commands,
            )?;
        }
    }
    let mut custom = BTreeMap::new();
    discover(&controller.dir, "commands", Source::Global, &mut custom)?;
    let mut builtin_commands = Vec::new();
    for (name, description) in crate::slash_commands::catalog() {
        let mut command = Command::new(name.into(), Source::Builtin, None);
        command.description = description.into();
        let paths = [project_commands.remove(name), custom.remove(name)]
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.path)
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        if !paths.is_empty() {
            command.conflict = Some(format!(
                "{} cannot override builtin {name}",
                paths.join(", ")
            ));
        }
        builtin_commands.push(command);
    }
    custom.extend(project_commands);
    builtin_commands.extend(custom.into_values());
    Ok(builtin_commands)
}

fn project_root(controller: &Controller, project: &str) -> Result<Option<PathBuf>, String> {
    controller
        .board
        .project(project)
        .map(|row| row.directory.map(PathBuf::from))
        .map_err(|err| err.to_string())
}

fn discover(
    base: &Path,
    relative: &str,
    source: Source,
    entries: &mut BTreeMap<String, Command>,
) -> Result<(), String> {
    // Do not discover command definitions through directory symlinks.
    let mut root = base.to_owned();
    for part in relative.split('/') {
        root.push(part);
        match fs::symlink_metadata(&root) {
            Ok(info) if info.is_dir() => {}
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(format!("{}: {error}", root.display())),
        }
    }
    let mut dirs = vec![(root, String::new())];
    while let Some((dir, prefix)) = dirs.pop() {
        for entry in fs::read_dir(&dir).map_err(|err| format!("{}: {err}", dir.display()))? {
            let entry = entry.map_err(|err| err.to_string())?;
            let file_type = entry.file_type().map_err(|err| err.to_string())?;
            let file_name = entry.file_name();
            let Some(part) = file_name.to_str() else {
                continue;
            };
            let part = if file_type.is_dir() {
                part
            } else if let Some(stem) = part.strip_suffix(".md").filter(|_| file_type.is_file()) {
                stem
            } else {
                continue;
            };
            if !valid_part(part) {
                continue;
            }
            let name = if prefix.is_empty() {
                format!("/{part}")
            } else {
                format!("{prefix}:{part}")
            };
            if file_type.is_dir() {
                dirs.push((entry.path(), name));
                continue;
            }
            let path = entry.path();
            let mut command = Command::new(name.clone(), source, Some(path.clone()));
            let relative = path.strip_prefix(base).expect("discovered below base");
            if let Err(err) = read_beneath(base, relative, TEMPLATE_LIMIT, true)
                .and_then(|text| command.parse(text))
            {
                command.conflict = Some(format!("{}: {err}", path.display()));
            }
            entries.insert(name, command);
        }
    }
    Ok(())
}

fn valid_part(part: &str) -> bool {
    !matches!(part, "" | "." | "..")
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(crate) fn run_shell(
    controller: &Controller,
    agent: &AgentDefinition,
    registry: &ToolRegistry,
    ctx: &ToolContext<'_>,
    shell: &str,
    sink: &mut Option<&mut dyn FnMut(ChatEvent)>,
) -> Result<String, String> {
    const TOOL: &str = "managed_shell";
    if !agent.tool_allow.is_empty() && !agent.tool_allow.iter().any(|name| name == TOOL) {
        return Err(format!("{TOOL} is not allowed for agent {}", agent.name));
    }
    let args = json!({ "command": shell });
    let event = crate::plugin_api::envelope(
        "tool_call",
        json!({
            "tool": TOOL, "arguments": args, "agent": agent.name, "card_id": ctx.card_id
        }),
    );
    if let Some(reason) = controller.plugins.emit("tool_call", &event, true).blocked {
        return Err(format!("{TOOL} blocked by plugin: {reason}"));
    }
    let permissions = &controller.permissions;
    let policy = || permissions.get(&agent.name).map(|set| set.evaluate(TOOL));
    let denied = || format!("{TOOL} is denied for agent {}", agent.name);
    match policy()? {
        ToolPermission::Deny => return Err(denied()),
        ToolPermission::Allow => {}
        ToolPermission::Ask => {
            let hash = crate::types::revision_of(args.to_string().as_bytes());
            let request = permissions.request(&agent.name, TOOL, &hash)?;
            let decision = match request.state {
                ApprovalState::Approved => Some(true),
                ApprovalState::Denied => Some(false),
                ApprovalState::Pending => {
                    if let Some(sink) = sink {
                        sink(ChatEvent::AwaitingApproval {
                            id: uuid::Uuid::new_v4().to_string(),
                            name: TOOL.into(),
                            request_id: request.id.clone(),
                            arguments: args.clone(),
                        });
                    }
                    permissions.wait_for_decision(
                        &agent.name,
                        TOOL,
                        &hash,
                        Instant::now() + Duration::from_secs(45),
                    )?
                }
            };
            match decision {
                Some(true) if policy()? != ToolPermission::Deny => {}
                Some(true) => return Err(denied()),
                Some(false) => return Err(format!("{TOOL} was denied by the operator")),
                None => return Err(format!("{TOOL} awaits operator approval ({})", request.id)),
            }
        }
    }
    registry
        .call(
            TOOL,
            &args,
            ctx,
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .map(|result| result.output)
        .map_err(|err| err.to_string())
}

fn truncate_shell(mut output: String) -> String {
    if output.len() > SHELL_LIMIT {
        const MARKER: &str = "\n[output truncated]";
        let mut end = SHELL_LIMIT - MARKER.len();
        while !output.is_char_boundary(end) {
            end -= 1;
        }
        output.truncate(end);
        output.push_str(MARKER);
    }
    output
}

fn read_beneath(
    root: &Path,
    path: &Path,
    limit: usize,
    no_symlinks: bool,
) -> Result<String, String> {
    if path.components().any(|part| {
        !matches!(
            part,
            std::path::Component::Normal(_) | std::path::Component::CurDir
        )
    }) {
        return Err("Path must be relative and cannot contain '..'".into());
    }
    let file = open_beneath(root, path, no_symlinks)?;
    if !file.metadata().map_err(|err| err.to_string())?.is_file() {
        return Err("Not a regular file".into());
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| err.to_string())?;
    if bytes.len() > limit {
        return Err(format!("File exceeds {limit} bytes"));
    }
    String::from_utf8(bytes).map_err(|_| "File is not UTF-8".into())
}

#[cfg(target_os = "linux")]
fn open_beneath(root: &Path, path: &Path, no_symlinks: bool) -> Result<File, String> {
    use rustix::fs::{open, openat2, Mode, OFlags, ResolveFlags};
    let dir = open(
        root,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|err| err.to_string())?;
    let mut resolve = ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS;
    if no_symlinks {
        resolve |= ResolveFlags::NO_SYMLINKS;
    }
    // Resolve and open together so a concurrent symlink change cannot escape
    // the selected root. NONBLOCK also prevents a replacement FIFO from waiting.
    openat2(
        dir,
        path,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
        resolve,
    )
    .map(File::from)
    .map_err(|err| err.to_string())
}

#[cfg(not(target_os = "linux"))]
fn open_beneath(_root: &Path, _path: &Path, _no_symlinks: bool) -> Result<File, String> {
    Err("Secure command file access requires Linux".into())
}
