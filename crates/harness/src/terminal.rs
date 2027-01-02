//! Terminal state is data held by the controller and replayed only as a
//! worker. Nothing the worker emits is evaluated in a controller process.
#![cfg_attr(windows, allow(dead_code))]
// The Windows tool surface is still Linux-gated, so on Windows this module
// compiles ahead of its callers; the store and the ConPTY session are the
// pieces the wiring task will connect.

use crate::sandbox::{Sandbox, WorkerOutput};
use crate::types::secret_name;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(target_os = "linux")]
use std::fs::File;
#[cfg(target_os = "linux")]
use std::io::{Read, Seek, Write};
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, FromRawFd};
#[cfg(target_os = "linux")]
use std::os::unix::net::UnixStream;
#[cfg(target_os = "linux")]
use std::path::Component;
use std::path::{Path, PathBuf};

pub(crate) const DEFAULT: &str = "default";
const MAX_TERMINALS: usize = 4;
const STATE_LIMIT: u64 = 128 * 1024;
const PROFILE: &str = "builtin source ./.entropy/terminal.sh";
#[cfg(target_os = "linux")]
const SHELL: &str = r#"
__entropy_restore=$1 __entropy_state=$2 __entropy_command=$3 __entropy_host=$4
shift 4
declare -A __entropy_baseline=()
while IFS= read -r __entropy_key; do
    __entropy_baseline[$__entropy_key]=${!__entropy_key}
done < <(compgen -e)
__entropy_original_path=$PATH
__entropy_root=$(builtin pwd -P)
__entropy_home=$HOME
__entropy_path_valid() {
    local __entropy_value=$1 __entropy_dir __entropy_existing __entropy_physical
    local -a __entropy_dirs
    [[ -n $__entropy_value && $__entropy_value != :* && $__entropy_value != *: && $__entropy_value != *::* ]] || return 1
    IFS=: builtin read -r -a __entropy_dirs <<< "$__entropy_value"
    ((${#__entropy_dirs[@]} <= 64)) || return 1
    for __entropy_dir in "${__entropy_dirs[@]}"; do
        [[ $__entropy_dir == /* && /$__entropy_dir/ != */../* && /$__entropy_dir/ != */./* ]] || return 1
        case ":$__entropy_original_path:" in
            *":$__entropy_dir:"*) continue ;;
        esac
        __entropy_existing=$__entropy_dir
        while [[ $__entropy_existing != / && ! -d $__entropy_existing ]]; do
            [[ ! -L $__entropy_existing ]] || return 1
            __entropy_existing=${__entropy_existing%/*}
            [[ -n $__entropy_existing ]] || __entropy_existing=/
        done
        __entropy_physical=$(builtin cd -P -- "$__entropy_existing" 2>/dev/null && builtin pwd -P) || return 1
        case "$__entropy_physical/" in
            "$__entropy_root/"*|"$__entropy_home/"*|/usr/local/*|/opt/*|/tmp/rustup/toolchains/*) ;;
            *) return 1 ;;
        esac
    done
}
__entropy_finish() {
    local __entropy_rc=$?
    if [[ -n ${__entropy_finished:-} ]]; then
        return "$__entropy_rc"
    fi
    __entropy_finished=yes
    local __entropy_options
    __entropy_options="$(builtin shopt -p; builtin set +o)" || :
    if [[ $- == *e* ]]; then
        __entropy_options+=$'\nset -o errexit'
    fi
    set +x +v +e +u
    {
        builtin printf '%s\0' "$(builtin pwd -P)"
        if [[ ${__entropy_path_refused:-} == yes ]] || ! __entropy_path_valid "${PATH:-}"; then
            builtin printf 'path-refused\0'
            PATH=$__entropy_original_path
        else
            builtin printf 'path-ok\0'
        fi
        builtin declare -f
        builtin printf '\0'
        builtin alias -p
        builtin printf '\0'
        builtin printf '%s\0' "$__entropy_options"
    } >&"$__entropy_state"
    while IFS= read -r __entropy_key; do
        if [[ ! -v __entropy_baseline[$__entropy_key] || "${!__entropy_key}" != "${__entropy_baseline[$__entropy_key]}" ]]; then
            builtin printf 'set\0%s\0%s\0' "$__entropy_key" "${!__entropy_key}" >&"$__entropy_state"
        fi
    done < <(builtin compgen -e)
    for __entropy_key in "${!__entropy_baseline[@]}"; do
        if [[ ! -v $__entropy_key ]]; then
            builtin printf 'unset\0%s\0\0' "$__entropy_key" >&"$__entropy_state"
        fi
    done
    return "$__entropy_rc"
}
builtin printf '%s\0' "$__entropy_original_path" >&"$__entropy_state"
shopt -s expand_aliases
builtin source /dev/fd/"$__entropy_restore"
builtin eval "exec $__entropy_restore<&-"
if ! __entropy_path_valid "${PATH:-}"; then PATH=$__entropy_original_path __entropy_path_refused=yes; fi
case "$(builtin pwd -P)/" in
    "$__entropy_root/"*|"$__entropy_home/"*) ;;
    *) [[ $__entropy_host == host ]] || builtin cd -P -- "$__entropy_root" ;;
esac
__entropy_finished=
trap '__entropy_finish' EXIT
builtin eval -- "$__entropy_command"
__entropy_finish
"#;

#[derive(Default, Clone, Serialize, Deserialize)]
struct State {
    cwd: String,
    env: BTreeMap<String, Option<String>>,
    script: String,
    /// Recorded on the host. State does not move into or out of the sandbox.
    #[serde(default)]
    host: bool,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub session: String,
    pub name: String,
    pub cwd: String,
    pub env_count: usize,
    pub venv: Option<String>,
    pub last_command: Option<String>,
    pub exit_code: Option<i32>,
    pub recent_commands: Vec<String>,
}

pub(crate) struct Terminal {
    connection: Connection,
    project: String,
    agent: String,
    session: String,
    name: String,
}

fn db(state_dir: &Path) -> Result<Connection, String> {
    let connection = Connection::open(state_dir.join("terminals.db")).map_err(error)?;
    connection
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(error)?;
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS terminal_states(
            project TEXT NOT NULL, agent TEXT NOT NULL, session TEXT NOT NULL, name TEXT NOT NULL,
            state TEXT, summary TEXT NOT NULL,
            PRIMARY KEY (project, agent, session, name)
        );",
        )
        .map_err(error)?;
    Ok(connection)
}

fn name_valid(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name
            .as_bytes()
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(b))
}

pub(crate) fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn list(
    connection: &Connection,
    project: &str,
    agent: &str,
    session: Option<&str>,
) -> Result<Vec<Summary>, String> {
    let mut statement = connection
        .prepare(
            "SELECT summary FROM terminal_states
         WHERE project=?1 AND agent=?2 AND (?3 IS NULL OR session=?3)
         ORDER BY rowid DESC LIMIT 100",
        )
        .map_err(error)?;
    let rows = statement
        .query_map(params![project, agent, session], |row| {
            row.get::<_, String>(0)
        })
        .map_err(error)?;
    rows.map(|row| serde_json::from_str(&row.map_err(error)?).map_err(error))
        .collect()
}

pub(crate) fn summaries(
    state_dir: &Path,
    project: &str,
    agent: &str,
    session: Option<&str>,
) -> Result<Vec<Summary>, String> {
    // The workstation brief also runs before the first model request.
    // Do not create the store just to report that it contains no terminals.
    match read_existing(state_dir)? {
        Some(connection) => list(&connection, project, agent, session),
        None => Ok(Vec::new()),
    }
}

fn read_existing(state_dir: &Path) -> Result<Option<Connection>, String> {
    let path = state_dir.join("terminals.db");
    if !path.try_exists().map_err(error)? {
        return Ok(None);
    }
    let connection =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(error)?;
    let exists = connection
        .table_exists(Some("main"), "terminal_states")
        .map_err(error)?;
    Ok(exists.then_some(connection))
}

#[cfg(test)]
mod summary_tests {
    use super::*;

    #[test]
    fn end_run_does_not_create_storage_and_clears_only_that_runs_state() {
        let state = crate::controller::Controller::scratch("terminal-end-run");
        std::fs::create_dir(&state).unwrap();
        let path = state.join("terminals.db");
        end_run(&state, "run").unwrap();
        assert!(!path.exists());

        let empty = Connection::open(&path).unwrap();
        end_run(&state, "run").unwrap();
        assert!(!empty.table_exists(Some("main"), "terminal_states").unwrap());
        drop(empty);

        let writable = db(&state).unwrap();
        writable
            .execute_batch(
                "INSERT INTO terminal_states VALUES ('project','agent','run','one','saved','{}'),
                                               ('project','agent','other','two','saved','{}');",
            )
            .unwrap();
        end_run(&state, "missing").unwrap();
        end_run(&state, "run").unwrap();
        let states: Vec<(Option<String>, String)> = writable
            .prepare("SELECT state, summary FROM terminal_states ORDER BY name")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            states,
            [(None, "{}".into()), (Some("saved".into()), "{}".into())]
        );
        drop(writable);
        std::fs::remove_dir_all(state).unwrap();
    }

    #[test]
    fn summaries_read_existing_rows_and_do_not_create_storage() {
        let state = crate::controller::Controller::scratch("terminal-summary");
        std::fs::create_dir(&state).unwrap();
        let path = state.join("terminals.db");
        let summaries = || summaries(&state, "project", "agent", Some("session")).unwrap();

        assert!(summaries().is_empty());
        assert!(!path.exists());

        let empty = Connection::open(&path).unwrap();
        assert!(summaries().is_empty());
        assert!(!empty.table_exists(Some("main"), "terminal_states").unwrap());
        drop(empty);

        let writable = db(&state).unwrap();
        let summary = serde_json::to_string(&Summary {
            name: "my-terminal".into(),
            ..Summary::default()
        })
        .unwrap();
        writable
            .execute(
                "INSERT INTO terminal_states VALUES ('project','agent','session','my-terminal',NULL,?1)",
                [&summary],
            )
            .unwrap();
        let rows = summaries();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "my-terminal");
        drop(writable);
        std::fs::remove_dir_all(state).unwrap();
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Snapshot {
    session: String,
    rows: Vec<(String, String, String, Option<String>, String)>,
}

pub(crate) fn snapshot(state_dir: &Path, session: &str) -> Result<Snapshot, String> {
    let db = db(state_dir)?;
    let mut stmt = db
        .prepare(
            "SELECT project, agent, name, state, summary FROM terminal_states WHERE session=?1",
        )
        .map_err(error)?;
    let rows = stmt
        .query_map([session], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .map_err(error)?
        .collect::<rusqlite::Result<_>>()
        .map_err(error)?;
    Ok(Snapshot {
        session: session.into(),
        rows,
    })
}

impl Snapshot {
    pub(crate) fn capture_current(&self, state_dir: &Path) -> Result<Self, String> {
        snapshot(state_dir, &self.session)
    }

    pub(crate) fn restore(&self, state_dir: &Path) -> Result<(), String> {
        let mut db = db(state_dir)?;
        let tx = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(error)?;
        tx.execute(
            "DELETE FROM terminal_states WHERE session=?1",
            [&self.session],
        )
        .map_err(error)?;
        for (project, agent, name, state, summary) in &self.rows {
            tx.execute(
                "INSERT INTO terminal_states VALUES (?1,?2,?3,?4,?5,?6)",
                params![project, agent, self.session, name, state, summary],
            )
            .map_err(error)?;
        }
        tx.commit().map_err(error)
    }
}

pub(crate) fn end_run(state_dir: &Path, session: &str) -> Result<(), String> {
    let Some(reader) = read_existing(state_dir)? else {
        return Ok(());
    };
    let active: bool = reader
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM terminal_states WHERE session=?1 AND state IS NOT NULL)",
            [session],
            |row| row.get(0),
        )
        .map_err(error)?;
    drop(reader);
    if !active {
        return Ok(());
    }
    let writer = Connection::open_with_flags(
        state_dir.join("terminals.db"),
        OpenFlags::SQLITE_OPEN_READ_WRITE,
    )
    .map_err(error)?;
    writer
        .busy_timeout(std::time::Duration::from_secs(5))
        .map_err(error)?;
    writer
        .execute(
            "UPDATE terminal_states SET state=NULL WHERE session=?1 AND state IS NOT NULL",
            [session],
        )
        .map(|_| ())
        .map_err(error)
}

fn initial_summary(session: &str, name: &str) -> Summary {
    Summary {
        session: session.into(),
        name: name.into(),
        cwd: ".".into(),
        ..Summary::default()
    }
}

impl Terminal {
    pub(crate) fn open(
        state_dir: &Path,
        project: &str,
        agent: &str,
        session: &str,
        name: &str,
    ) -> Result<Self, String> {
        if !name_valid(name) {
            return Err(
                "invalid terminal name (use 1–40 letters, numbers, underscores or hyphens)".into(),
            );
        }
        let mut connection = db(state_dir)?;
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(error)?;
        tx.execute(
            "INSERT OR IGNORE INTO terminal_states VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            params![
                project,
                agent,
                session,
                DEFAULT,
                serde_json::to_string(&initial_summary(session, DEFAULT)).map_err(error)?
            ],
        )
        .map_err(error)?;
        tx.execute(
            "INSERT OR IGNORE INTO terminal_states VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            params![
                project,
                agent,
                session,
                name,
                serde_json::to_string(&initial_summary(session, name)).map_err(error)?
            ],
        )
        .map_err(error)?;
        let count: i64 = tx
            .query_row(
                "SELECT count(*) FROM terminal_states WHERE project=?1 AND agent=?2 AND session=?3",
                params![project, agent, session],
                |row| row.get(0),
            )
            .map_err(error)?;
        if count > MAX_TERMINALS as i64 {
            return Err(format!(
                "at most {MAX_TERMINALS} terminals per session, including default"
            ));
        }
        tx.commit().map_err(error)?;
        Ok(Self {
            connection,
            project: project.into(),
            agent: agent.into(),
            session: session.into(),
            name: name.into(),
        })
    }

    pub(crate) fn manage(
        state_dir: &Path,
        project: &str,
        agent: &str,
        session: &str,
        name: &str,
        action: &str,
    ) -> Result<serde_json::Value, String> {
        use serde_json::json;
        if !name_valid(name) {
            return Err("invalid terminal name".into());
        }
        let db = db(state_dir)?;
        let mut rows = list(&db, project, agent, Some(session))?;
        if !rows.iter().any(|row| row.name == DEFAULT) {
            rows.push(initial_summary(session, DEFAULT));
        }
        match action {
            "list" => Ok(json!(rows)),
            "show" => rows
                .into_iter()
                .find(|row| row.name == name)
                .map(|row| json!(row))
                .ok_or_else(|| "terminal not found".into()),
            "reset" | "close" => {
                if action == "close" && name == DEFAULT {
                    return Err("the default terminal cannot close; reset it instead".into());
                }
                if !rows.iter().any(|row| row.name == name) {
                    return Err("terminal not found".into());
                }
                db.execute(
                    "DELETE FROM terminal_states WHERE project=?1 AND agent=?2 AND session=?3 AND name=?4",
                    params![project, agent, session, name],
                ).map_err(error)?;
                // A reset keeps the existing terminal slot; a close releases it.
                if action == "reset" {
                    Self::open(state_dir, project, agent, session, name)?;
                }
                Ok(json!({"terminal": name, "action": action}))
            }
            _ => Err("terminal action must be list, show, reset or close".into()),
        }
    }

    fn load(&self) -> Result<(Option<State>, Summary), String> {
        let (state, summary): (Option<String>, String) = self.connection.query_row(
            "SELECT state, summary FROM terminal_states WHERE project=?1 AND agent=?2 AND session=?3 AND name=?4",
            params![self.project, self.agent, self.session, self.name],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional().map_err(error)?.ok_or("terminal closed")?;
        Ok((
            state
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(error)?,
            serde_json::from_str(&summary).map_err(error)?,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run(
        &self,
        sandbox: &Sandbox,
        root: &Path,
        command: &str,
        timeout: u64,
        secrets: &[(&str, &str)],
        writable: Option<&[PathBuf]>,
        #[cfg(target_os = "linux")] workstation: Option<&crate::workstation::Run>,
        cancellation: Option<&crate::subagents::Cancellation>,
    ) -> Result<(WorkerOutput, String), String> {
        let root = root.canonicalize().map_err(error)?;
        #[cfg(windows)]
        let root = powershell_root(&root)?;
        let root = root.as_path();
        #[cfg(target_os = "linux")]
        let _home_guard = workstation
            .map(crate::workstation::Run::before_command)
            .transpose()?;
        let (saved, mut summary) = self.load()?;
        let host = sandbox.terminal_policy_allows();
        // Windows state always comes from the host.
        #[cfg(target_os = "linux")]
        let saved = saved.filter(|state| state.host == host);
        let mut notice = String::new();
        let clean = State {
            host,
            ..State::default()
        };
        #[cfg(target_os = "linux")]
        let profile = root.join(".entropy/terminal.sh");
        #[cfg(target_os = "linux")]
        let mut initial = None;
        #[cfg(target_os = "linux")]
        if saved.is_none()
            && sandbox.confined()
            && profile.canonicalize().ok().as_deref() == Some(profile.as_path())
            && profile.is_file()
        {
            match invoke(
                sandbox,
                root,
                &clean,
                PROFILE,
                30,
                &[],
                writable,
                workstation,
                host,
                cancellation,
            ) {
                Ok((worker, state, profile_notice))
                    if worker.unconfined.is_none()
                        && worker.output.status.success()
                        && state.is_some() =>
                {
                    initial = state;
                    notice.push_str(&profile_notice);
                }
                _ => notice.push_str("\n[terminal profile failed; started clean]"),
            }
            if let Some(ws) = workstation {
                let after = ws.quota_notice();
                if !after.is_empty() {
                    return Err(after);
                }
            }
        }
        #[cfg(target_os = "linux")]
        let prior = saved.as_ref().or(initial.as_ref()).unwrap_or(&clean);
        #[cfg(windows)]
        let prior = saved.as_ref().unwrap_or(&clean);
        let (worker, captured, step_notice) = invoke(
            sandbox,
            root,
            prior,
            command,
            timeout,
            secrets,
            writable,
            #[cfg(target_os = "linux")]
            workstation,
            #[cfg(target_os = "linux")]
            host,
            cancellation,
        )?;
        if worker.interrupted.is_some() {
            return Ok((worker, String::new()));
        }
        notice.push_str(&step_notice);
        #[cfg(target_os = "linux")]
        if let Some(ws) = workstation {
            notice.push_str(&ws.quota_notice());
            if !ws.overlay() {
                notice.push_str("\n[workstation overlay unavailable; home only]");
            }
        }
        let state = captured.as_ref().unwrap_or(prior);
        summary.cwd = display_path(&state.cwd, root);
        summary.env_count = state.env.len();
        summary.venv = state
            .env
            .get("VIRTUAL_ENV")
            .and_then(|item| item.as_deref())
            .map(|value| display_path(value, root));
        let last = if secrets.is_empty() {
            redact(command, secrets)
        } else {
            "[REDACTED command]".into()
        };
        let last: String = last.chars().take(240).collect();
        summary.last_command = Some(last.clone());
        summary.exit_code = Some(worker.output.status.code().unwrap_or(-1));
        summary.recent_commands.push(last);
        if summary.recent_commands.len() > 8 {
            summary.recent_commands.remove(0);
        }
        self.connection.execute(
            "UPDATE terminal_states SET state=?5, summary=?6 WHERE project=?1 AND agent=?2 AND session=?3 AND name=?4",
            params![self.project, self.agent, self.session, self.name, serde_json::to_string(state).map_err(error)?, serde_json::to_string(&summary).map_err(error)?],
        ).map_err(error)?;
        let venv = summary
            .venv
            .as_ref()
            .map(|v| format!(" · venv {v}"))
            .unwrap_or_default();
        let exit = summary.exit_code.unwrap_or(-1);
        Ok((
            worker,
            format!(
                "{notice}\n[terminal {} · cwd {} · env +{}{venv} · exit {exit}]",
                summary.name, summary.cwd, summary.env_count
            ),
        ))
    }
}

pub(crate) fn redact(value: &str, secrets: &[(&str, &str)]) -> String {
    let mut result = value.to_owned();
    let mut values: Vec<_> = secrets
        .iter()
        .map(|(_, value)| *value)
        .filter(|value| !value.is_empty())
        .collect();
    values.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
    for value in values {
        result = result.replace(value, "[REDACTED]");
    }
    let result = redact_shell_secrets(&result);
    crate::traces::TraceStore::redact(&result).replace("[redacted]", "[REDACTED]")
}

fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_flag_byte(byte: u8) -> bool {
    is_ident_byte(byte) || byte == b'-'
}

fn is_shell_delim(byte: u8) -> bool {
    byte.is_ascii_whitespace() || matches!(byte, b';' | b'|' | b'&' | b'<' | b'>' | b'(' | b')')
}

fn secret_flag(flag: &str) -> bool {
    let normalized = flag.to_ascii_uppercase().replace('-', "_");
    [
        "PASSWORD",
        "PASSWD",
        "SECRET",
        "TOKEN",
        "CREDENTIAL",
        "API_KEY",
        "PRIVATE_KEY",
    ]
    .iter()
    .any(|part| {
        normalized == *part
            || normalized
                .strip_suffix(part)
                .is_some_and(|prefix| prefix.ends_with('_'))
    })
}

fn skip_ascii_ws(bytes: &[u8], mut i: usize) -> usize {
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}

fn line_end(bytes: &[u8], start: usize) -> usize {
    bytes[start..]
        .iter()
        .position(|byte| matches!(byte, b'\n' | b'\r'))
        .map_or(bytes.len(), |len| start + len)
}

fn skip_escaped(raw: &str, backslash: usize) -> usize {
    let next = backslash + 1;
    next + raw[next..].chars().next().map_or(0, char::len_utf8)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Quote {
    byte: u8,
    escapes: bool,
}

fn skip_quoted(raw: &str, start: usize, quote: u8, escapes: bool) -> Option<usize> {
    let bytes = raw.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        if bytes[i] == quote {
            return Some(i);
        }
        if escapes && bytes[i] == b'\\' {
            i = skip_escaped(raw, i);
            continue;
        }
        i += 1;
    }
    None
}

fn skip_escaped_quote(raw: &str, start: usize) -> Option<usize> {
    let bytes = raw.as_bytes();
    let mut i = start + 2;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if bytes.get(i + 1) == Some(&b'"') {
                return Some(i);
            }
            i = skip_escaped(raw, i);
            continue;
        }
        i += 1;
    }
    None
}

fn skip_balanced(raw: &str, mut i: usize, open: u8, close: u8) -> (usize, bool) {
    let bytes = raw.as_bytes();
    let mut depth = 1usize;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'$' && bytes.get(i + 1) == Some(&b'\'') {
            let Some(end) = skip_quoted(raw, i + 1, b'\'', true) else {
                return (line_end(bytes, i + 2), true);
            };
            i = end + 1;
        } else if matches!(byte, b'\'' | b'"') {
            let Some(end) = skip_quoted(raw, i, byte, byte == b'"') else {
                return (line_end(bytes, i + 1), true);
            };
            i = end + 1;
        } else if byte == b'\\' {
            i = skip_escaped(raw, i);
        } else if byte == open {
            depth += 1;
            i += 1;
        } else if byte == close {
            depth -= 1;
            i += 1;
            if depth == 0 {
                return (i, false);
            }
        } else {
            i += 1;
        }
    }
    (i, false)
}

fn skip_backtick(raw: &str, mut i: usize) -> usize {
    let bytes = raw.as_bytes();
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i = skip_escaped(raw, i);
        } else if bytes[i] == b'`' {
            return i + 1;
        } else {
            i += 1;
        }
    }
    i
}

fn skip_shell_word(raw: &str, mut i: usize, escapes: bool) -> (usize, bool) {
    let bytes = raw.as_bytes();
    while i < bytes.len() && !is_shell_delim(bytes[i]) {
        match bytes[i] {
            b'$' if bytes.get(i + 1) == Some(&b'\'') => {
                let Some(close) = skip_quoted(raw, i + 1, b'\'', true) else {
                    return (line_end(bytes, i + 2), true);
                };
                i = close + 1;
            }
            b'\'' | b'"' => {
                let Some(close) = skip_quoted(raw, i, bytes[i], bytes[i] == b'"') else {
                    return (line_end(bytes, i + 1), true);
                };
                i = close + 1;
            }
            b'\\' if escapes => i = skip_escaped(raw, i),
            b'$' if bytes.get(i + 1) == Some(&b'(') => {
                let (next, unclosed) = skip_balanced(raw, i + 2, b'(', b')');
                if unclosed {
                    return (next, true);
                }
                i = next;
            }
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                let (next, unclosed) = skip_balanced(raw, i + 2, b'{', b'}');
                if unclosed {
                    return (next, true);
                }
                i = next;
            }
            b'`' => i = skip_backtick(raw, i + 1),
            _ => i += 1,
        }
    }
    (i, false)
}

fn shell_value_span(raw: &str, start: usize, outer: Option<Quote>) -> (usize, usize, &'static str) {
    let bytes = raw.as_bytes();
    let Some(&first) = bytes.get(start) else {
        return (start, start, "[REDACTED]");
    };
    if is_shell_delim(first) {
        return (start, start, "[REDACTED]");
    }
    let escapes = outer.is_none_or(|quote| quote.escapes);
    if outer.is_some_and(|quote| quote.byte == b'"' && quote.escapes)
        && bytes[start..].starts_with(b"\\\"")
    {
        if let Some(close) = skip_escaped_quote(raw, start) {
            let after = close + 2;
            if bytes.get(after).is_none_or(|b| is_shell_delim(*b)) {
                return (start, after, "[REDACTED]");
            }
            let (end, _) = skip_shell_word(raw, after, true);
            return (start, end, "[REDACTED]");
        }
        return (start, line_end(bytes, start), "[REDACTED]");
    }
    let quoted = if first == b'$' && bytes.get(start + 1) == Some(&b'\'') {
        Some((start + 1, start + 2, b'\'', true))
    } else if matches!(first, b'\'' | b'"') {
        Some((start, start + 1, first, first == b'"'))
    } else {
        None
    };
    if let Some((qstart, content_start, qbyte, qescapes)) = quoted {
        let Some(close) = skip_quoted(raw, qstart, qbyte, qescapes) else {
            if outer.is_none() {
                let from = skip_ascii_ws(bytes, content_start);
                let end = if bytes[from..].starts_with(b"-----BEGIN") {
                    bytes.len()
                } else {
                    line_end(bytes, from)
                };
                return (start, end, "[REDACTED] (unclosed quote)");
            }
            return (start, line_end(bytes, start), "[REDACTED]");
        };
        let after = close + 1;
        if bytes.get(after).is_none_or(|b| is_shell_delim(*b)) {
            return (content_start, close, "[REDACTED]");
        }
        let (end, unclosed) = skip_shell_word(raw, after, escapes);
        let marker = if unclosed && outer.is_none() {
            "[REDACTED] (unclosed quote)"
        } else {
            "[REDACTED]"
        };
        return (start, end, marker);
    }
    let (end, unclosed) = skip_shell_word(raw, start, escapes);
    let marker = if unclosed && outer.is_none() {
        "[REDACTED] (unclosed quote)"
    } else {
        "[REDACTED]"
    };
    (start, end, marker)
}

fn redact_shell_secrets(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::new();
    let mut copied = 0;
    let mut cursor = 0;
    let mut outer_quote: Option<(Quote, usize, usize)> = None;
    while cursor < bytes.len() {
        if let Some((quote, _, quote_end)) = outer_quote {
            if cursor >= quote_end {
                outer_quote = None;
                if cursor == quote_end {
                    cursor += 1;
                    continue;
                }
            } else if quote.escapes && bytes[cursor] == b'\\' {
                cursor = skip_escaped(raw, cursor).min(quote_end);
                continue;
            }
        } else {
            if bytes[cursor] == b'\\' {
                cursor = skip_escaped(raw, cursor);
                continue;
            }
            if bytes[cursor] == b'$' && bytes.get(cursor + 1) == Some(&b'\'') {
                let quote = Quote {
                    byte: b'\'',
                    escapes: true,
                };
                let quote_end =
                    skip_quoted(raw, cursor + 1, quote.byte, quote.escapes).unwrap_or(bytes.len());
                outer_quote = Some((quote, cursor + 2, quote_end));
                cursor += 2;
                continue;
            }
            if matches!(bytes[cursor], b'\'' | b'"') {
                let quote = Quote {
                    byte: bytes[cursor],
                    escapes: bytes[cursor] == b'"',
                };
                let quote_end =
                    skip_quoted(raw, cursor, quote.byte, quote.escapes).unwrap_or(bytes.len());
                outer_quote = Some((quote, cursor + 1, quote_end));
                cursor += 1;
                continue;
            }
        }
        let seg_end = outer_quote.map_or(bytes.len(), |(_, _, end)| end);
        let seg = &raw[..seg_end];
        let seg_bytes = seg.as_bytes();
        let outer = outer_quote.map(|(quote, _, _)| quote);
        let at_token_start = cursor == 0
            || is_shell_delim(bytes[cursor - 1])
            || outer_quote.is_some_and(|(_, start, _)| cursor == start);
        if at_token_start && seg_bytes[cursor..].starts_with(b"--") {
            let name_start = cursor + 2;
            if seg_bytes.get(name_start).is_some_and(|b| is_ident_byte(*b)) {
                let mut name_end = name_start;
                while seg_bytes.get(name_end).is_some_and(|b| is_flag_byte(*b)) {
                    name_end += 1;
                }
                let flag = &seg[name_start..name_end];
                if seg_bytes.get(name_end) == Some(&b'=')
                    && seg_bytes.get(name_end + 1) != Some(&b'=')
                {
                    if secret_name(&flag.replace('-', "_")) {
                        let (from, to, marker) = shell_value_span(seg, name_end + 1, outer);
                        if from < to {
                            out.push_str(&raw[copied..from]);
                            out.push_str(marker);
                            copied = to;
                            cursor = to;
                            continue;
                        }
                    }
                    cursor = name_end + 1;
                    continue;
                }
                if secret_flag(flag)
                    && seg_bytes
                        .get(name_end)
                        .is_some_and(|b| matches!(b, b' ' | b'\t'))
                {
                    let mut val_start = name_end;
                    while seg_bytes
                        .get(val_start)
                        .is_some_and(|b| matches!(b, b' ' | b'\t'))
                    {
                        val_start += 1;
                    }
                    if seg_bytes
                        .get(val_start)
                        .is_some_and(|b| !is_shell_delim(*b) && !matches!(b, b'-' | b'#'))
                    {
                        let (from, to, marker) = shell_value_span(seg, val_start, outer);
                        if from < to {
                            out.push_str(&raw[copied..from]);
                            out.push_str(marker);
                            copied = to;
                            cursor = to;
                            continue;
                        }
                    }
                }
                cursor = name_end;
                continue;
            }
        }
        if is_ident_byte(seg_bytes[cursor])
            && (cursor == 0 || !is_ident_byte(seg_bytes[cursor - 1]))
        {
            let mut ident_end = cursor;
            while seg_bytes.get(ident_end).is_some_and(|b| is_ident_byte(*b)) {
                ident_end += 1;
            }
            let assign_eq = if seg_bytes.get(ident_end) == Some(&b'+') {
                ident_end + 1
            } else {
                ident_end
            };
            if seg_bytes.get(assign_eq) == Some(&b'=')
                && seg_bytes.get(assign_eq + 1) != Some(&b'=')
            {
                if secret_name(&seg[cursor..ident_end]) {
                    let (from, to, marker) = shell_value_span(seg, assign_eq + 1, outer);
                    if from < to {
                        out.push_str(&raw[copied..from]);
                        out.push_str(marker);
                        copied = to;
                        cursor = to;
                        continue;
                    }
                }
                cursor = assign_eq + 1;
                continue;
            }
            cursor = ident_end;
            continue;
        }
        cursor += 1;
    }
    out.push_str(&raw[copied..]);
    out
}

fn display_path(value: &str, root: &Path) -> String {
    let text = Path::new(value)
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .unwrap_or(value);
    if text.is_empty() {
        return ".".into();
    }
    let safe: String = redact(text, &[])
        .chars()
        .filter(|ch| !ch.is_control() && !matches!(ch, ']' | '·'))
        .take(120)
        .collect();
    if safe.is_empty() {
        ".".into()
    } else {
        safe
    }
}

pub(crate) fn env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|ch| ch == b'_' || ch.is_ascii_alphabetic())
        && bytes.all(|ch| ch == b'_' || ch.is_ascii_alphanumeric())
}

#[cfg(target_os = "linux")]
fn quoted(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(target_os = "linux")]
fn admissible_path(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        && !path
            .as_os_str()
            .as_encoded_bytes()
            .split(|byte| *byte == b'/')
            .any(|component| component == b".")
}

#[cfg(target_os = "linux")]
fn allowed_path(value: &str, baseline: &str, root: &Path, home: Option<&Path>) -> bool {
    value.split(':').all(|dir| {
        let path = Path::new(dir);
        admissible_path(path)
            && (baseline.split(':').any(|entry| entry == dir)
                || path.starts_with(root)
                || home.is_some_and(|home| path.starts_with(home))
                || ["/usr/local", "/opt", "/tmp/rustup/toolchains"]
                    .iter()
                    .any(|base| path.starts_with(base)))
    })
}

#[cfg(target_os = "linux")]
fn launch_script(state: &State) -> Result<File, String> {
    let fd = unsafe { libc::memfd_create(c"entropy-terminal-replay".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(error(std::io::Error::last_os_error()));
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    if !state.cwd.is_empty() {
        writeln!(
            file,
            "builtin cd -- {} 2>/dev/null || :",
            quoted(&state.cwd)
        )
        .map_err(error)?;
    }
    for (name, value) in &state.env {
        if let Some(value) = value {
            writeln!(file, "builtin export {name}={}", quoted(value)).map_err(error)?;
        } else {
            writeln!(file, "builtin unset {name}").map_err(error)?;
        }
    }
    file.write_all(state.script.as_bytes()).map_err(error)?;
    file.rewind().map_err(error)?;
    Ok(file)
}

#[cfg(target_os = "linux")]
fn parse(
    data: &[u8],
    root: &Path,
    home: Option<&Path>,
    host: bool,
    secrets: &[(&str, &str)],
) -> Option<(State, Vec<String>, bool)> {
    let data = std::str::from_utf8(data).ok()?;
    let mut fields = data.split_terminator('\0');
    let base_path = fields.next()?;
    let cwd = fields.next()?;
    let path_refused = fields.next()?;
    let functions = fields.next()?;
    let aliases = fields.next()?;
    let options = fields.next()?;
    let mut blocked = path_refused == "path-refused";
    let mut state = State {
        host,
        ..State::default()
    };
    let mut sensitive: Vec<_> = secrets
        .iter()
        .map(|(_, value)| value.to_string())
        .filter(|v| !v.is_empty())
        .collect();
    let mut proposed = Vec::new();
    while let Some(action) = fields.next() {
        let name = fields.next()?;
        let value = fields.next()?;
        if !env_name(name) || name.starts_with("__entropy_") {
            continue;
        }
        if secret_name(name) || secrets.iter().any(|(key, _)| *key == name) {
            if !value.is_empty() {
                sensitive.push(value.into());
            }
            continue;
        }
        if crate::sandbox::reserved_env(name) && name != "PATH"
            || matches!(
                name,
                "_" | "SHLVL" | "PWD" | "OLDPWD" | "CDPATH" | "PROMPT_COMMAND" | "IFS"
            )
        {
            continue;
        }
        if name == "PATH" && (action != "set" || !allowed_path(value, base_path, root, home)) {
            blocked = true;
            continue;
        }
        proposed.push((name, (action == "set").then_some(value)));
    }
    // Redaction must also cover common token shapes exported under an
    // otherwise ordinary name, including copies of such values in stdout.
    for (_, value) in &proposed {
        if let Some(value) =
            value.filter(|value| crate::traces::TraceStore::redact(value) != *value)
        {
            sensitive.push(value.to_owned());
        }
    }
    let safe = |value: &str| {
        !sensitive.iter().any(|secret| value.contains(secret))
            && crate::traces::TraceStore::redact(value) == value
    };
    let path = Path::new(cwd);
    if admissible_path(path)
        && safe(cwd)
        && (host || path.starts_with(root) || home.is_some_and(|home| path.starts_with(home)))
    {
        state.cwd = cwd.into();
    }
    for (name, value) in proposed {
        if value.is_none_or(safe) {
            state.env.insert(name.into(), value.map(str::to_owned));
        }
    }
    // `declare -f` includes our recorder and any command's functions. Remove
    // the recorder by its exact prefix; its definitions have no nested body
    // closing brace at column 1.
    let mut internal = false;
    for line in functions.split_inclusive('\n') {
        if line.starts_with("__entropy_") {
            internal = true;
        }
        if internal {
            if line == "}\n" {
                internal = false;
            }
            continue;
        }
        state.script.push_str(line);
    }
    if !safe(&state.script)
        || state
            .script
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(secret_name)
    {
        state.script.clear();
    }
    if safe(aliases)
        && !aliases
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .any(secret_name)
    {
        state.script.push_str(aliases);
    }
    // Do not replay command execution modes that interfere with the wrapper.
    for line in options.lines().filter(|line| {
        (line.starts_with("shopt -s ")
            || line.starts_with("shopt -u ")
            || line.starts_with("set -o ")
            || line.starts_with("set +o "))
            && line.split_whitespace().count() == 3
            && line.split_whitespace().last().is_some_and(|name| {
                env_name(name) && !matches!(name, "noexec" | "verbose" | "xtrace" | "posix")
            })
    }) {
        state.script.push_str(line);
        state.script.push('\n');
    }
    Some((state, sensitive, blocked))
}

#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn invoke(
    sandbox: &Sandbox,
    root: &Path,
    initial: &State,
    command: &str,
    timeout: u64,
    secrets: &[(&str, &str)],
    writable: Option<&[PathBuf]>,
    workstation: Option<&crate::workstation::Run>,
    // Decided once per command: it also selected the saved state.
    host: bool,
    cancellation: Option<&crate::subagents::Cancellation>,
) -> Result<(WorkerOutput, Option<State>, String), String> {
    let replay = launch_script(initial)?;
    let (read, write) = UnixStream::pair().map_err(error)?;
    let write: File = std::os::fd::OwnedFd::from(write).into();
    let args = vec![
        "--kill-after=1s".into(),
        format!("{timeout}s"),
        "/bin/bash".into(),
        "--noprofile".into(),
        "--norc".into(),
        "-c".into(),
        SHELL.into(),
        "entropy-terminal".into(),
        replay.as_raw_fd().to_string(),
        write.as_raw_fd().to_string(),
        command.to_owned(),
        if host { "host" } else { "sandbox" }.into(),
    ];
    let closer = read.try_clone().map_err(error)?;
    let read = std::thread::spawn(move || {
        let mut data = Vec::new();
        read.take(STATE_LIMIT + 1).read_to_end(&mut data)?;
        Ok::<_, std::io::Error>(data)
    });
    let worker = if host {
        sandbox.run_with_fds(
            root,
            "/usr/bin/timeout",
            &args,
            secrets,
            writable,
            "target",
            cancellation,
            &[replay.as_raw_fd(), write.as_raw_fd()],
        )
    } else {
        sandbox.run_terminal(
            root,
            &args,
            secrets,
            writable,
            &[&replay, &write],
            workstation,
            cancellation,
        )
    };
    drop(write);
    // A host command can leave a process that still holds the state socket.
    // The shell has exited, so the state is already sent.
    for _ in 0..100 {
        if read.is_finished() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = closer.shutdown(std::net::Shutdown::Read);
    let mut worker = worker?;
    let data = read
        .join()
        .map_err(|_| "terminal state reader failed")?
        .map_err(error)?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let result = if data.len() as u64 <= STATE_LIMIT {
        let home = if host {
            home.as_deref()
        } else {
            workstation.map(crate::workstation::Run::home_mount)
        };
        parse(&data, root, home, host, secrets)
    } else {
        None
    };
    let Some((state, sensitive, blocked)) = result else {
        return Ok((worker, None, "\n[terminal state not recorded]".into()));
    };
    for stream in [&mut worker.output.stdout, &mut worker.output.stderr] {
        let mut output = String::from_utf8_lossy(stream).into_owned();
        if !sensitive.is_empty() {
            let mut sensitive = sensitive.clone();
            sensitive.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
            for value in &sensitive {
                output = output.replace(value, "[REDACTED]");
            }
        }
        *stream = crate::traces::TraceStore::redact(&output).into_bytes();
    }
    let notice = if blocked {
        "\n[PATH change refused: use workspace, home or toolchain folders]"
    } else {
        ""
    };
    Ok((worker, Some(state), notice.into()))
}

/// PowerShell's filesystem provider expects a drive or UNC working directory,
/// not the verbatim prefix returned by Windows canonicalization. Only change
/// the spelling when the ordinary path resolves to the same workspace.
#[cfg(windows)]
fn powershell_root(canonical: &Path) -> Result<PathBuf, String> {
    let path = canonical.to_str().ok_or("non-Unicode terminal workspace")?;
    let ordinary = if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{share}"))
    } else {
        PathBuf::from(path.strip_prefix(r"\\?\").unwrap_or(path))
    };
    if !ordinary.is_absolute() || ordinary.canonicalize().map_err(error)? != canonical {
        return Err("workspace cannot be represented as a PowerShell path".into());
    }
    Ok(ordinary)
}

/// The Windows session runs one command inside a ConPTY pseudoconsole under
/// the existing policy: only an explicit `Mode::Off` worker runs here, as on
/// the W2 unconfined path, and the job object ends the whole tree on stop,
/// timeout, cancel and drop. ConPTY merges stdout and stderr into one
/// console stream, so the session reports one output stream.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
fn invoke(
    sandbox: &Sandbox,
    root: &Path,
    initial: &State,
    command: &str,
    timeout: u64,
    secrets: &[(&str, &str)],
    _writable: Option<&[PathBuf]>,
    cancellation: Option<&crate::subagents::Cancellation>,
) -> Result<(WorkerOutput, Option<State>, String), String> {
    // The existing policy is the only admission: workspace enforcement first,
    // then the same decision the tool surface uses. Required and BestEffort
    // never reach a session, and nothing falls back implicitly.
    sandbox.workspace_admission()?;
    if !sandbox.terminal_policy_allows() {
        return Err("worker sandbox required: the Windows terminal runs unconfined".into());
    }
    let dir = std::env::temp_dir().join(format!("entropy-terminal-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).map_err(error)?;
    let script_path = dir.join("session.ps1");
    let state_path = dir.join("state.json");
    let text = crate::windows_terminal::session_script(
        (!initial.cwd.is_empty()).then_some(initial.cwd.as_str()),
        &initial.env,
        command,
        &state_path,
    );
    // A UTF-8 BOM lets Windows PowerShell 5.1 read the script as UTF-8.
    std::fs::write(&script_path, format!("\u{feff}{text}")).map_err(error)?;
    // The worker environment: the same allowlist the unconfined path
    // forwards, plus this run's secrets.
    let mut env: Vec<(String, String)> = Vec::new();
    for key in [
        "PATH",
        "HOME",
        "LANG",
        "TERM",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "RUSTUP_TOOLCHAIN",
    ] {
        if let Some(value) = std::env::var_os(key) {
            env.push((key.to_string(), value.to_string_lossy().into_owned()));
        }
    }
    env.push((
        "CARGO_TARGET_DIR".into(),
        root.join("target").to_string_lossy().into_owned(),
    ));
    for (name, value) in secrets {
        env.push(((*name).to_string(), (*value).to_string()));
    }
    let script_arg = script_path.to_string_lossy().into_owned();
    let mut session = crate::windows_terminal::Session::spawn(
        crate::windows_exec::powershell_program(),
        &["-NoProfile", "-NonInteractive", "-File", &script_arg],
        root,
        &env,
        120,
        30,
    )
    .map_err(|err| format!("terminal: {err}"))?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(timeout.max(1));
    let (code, output, interrupted) = session.wait(cancellation, Some(deadline)).map_err(error)?;
    let state_data = std::fs::read(&state_path).ok();
    let _ = std::fs::remove_dir_all(&dir);
    let mut state = None;
    let mut sensitive = Vec::new();
    if let Some(data) = state_data {
        if let Some(parsed) =
            crate::windows_terminal::parse_session_state(&data, root, None, secrets)
        {
            sensitive = parsed.sensitive;
            state = Some(State {
                cwd: parsed.cwd,
                env: parsed.env,
                script: String::new(),
                host: true,
            });
        }
    }
    let mut text = String::from_utf8_lossy(&output).into_owned();
    if !sensitive.is_empty() {
        for value in &sensitive {
            text = text.replace(value, "[REDACTED]");
        }
    }
    let output = std::process::Output {
        status: {
            use std::os::windows::process::ExitStatusExt;
            std::process::ExitStatus::from_raw(code)
        },
        stdout: crate::traces::TraceStore::redact(&text).into_bytes(),
        stderr: Vec::new(),
    };
    Ok((
        WorkerOutput {
            output,
            unconfined: Some("project sandbox.mode is off".into()),
            interrupted,
            network_notice: "unconfined; network isolation is not enforced",
        },
        state,
        String::new(),
    ))
}
