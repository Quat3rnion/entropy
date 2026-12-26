//! One run of an approved script: the fixed `sudo` and `ssh` command lines and
//! the stdin protocol that keeps the password away from the script.
//!
//! The controller sends the password only after `sudo` showed its prompt, and
//! the script only after the root shell said that it is ready. The root shell
//! drops everything before the begin marker, reads the rest to the end of stdin
//! and runs the script with stdin from `/dev/null`.
//!
//! Over SSH, the login shell of the target reads the command line. Each word is
//! in single quotes and holds no quote and no backslash, so that bash, dash,
//! zsh and fish give the same bytes. The root program goes as base64, and the
//! paths and the script go on stdin.

use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// The longest output kept from each stream.
const LIMIT: usize = 32 * 1024;
/// The longest wait for `sudo` (and the SSH login) before the script starts.
const AUTH_WAIT: Duration = Duration::from_secs(40);
/// Extra time for the remote `timeout` command to end the script by itself.
const GRACE: Duration = Duration::from_secs(10);
/// The wait for the output after the script ended.
const PIPE_WAIT: Duration = Duration::from_secs(5);

/// Start the root side: a fixed PATH, then the program from its base64 word.
const LOADER: &str = r#"PATH=/usr/sbin:/usr/bin:/sbin:/bin:/run/current-system/sw/bin; export PATH; eval "$(printf %s "$0" | base64 -d)""#;

/// Choose `sudo` on an SSH target from fixed paths, never from PATH. It runs as
/// `sh -c PICK entropy-sudo TRUSTED_ONLY COUNT PATH... SUDO_ARGUMENTS...`.
const PICK: &str = r#"PATH=/usr/bin:/bin:/run/current-system/sw/bin; LC_ALL=C; export PATH LC_ALL
t=$1; n=$2; shift 2; s=
while [ "$n" -gt 0 ]; do
if [ -z "$s" ] && [ -f "$1" ] && [ -x "$1" ]; then
if [ "$t" = 0 ] || { [ -u "$1" ] && [ "$(stat -Lc %u "$1")" = 0 ]; }; then s=$1; fi
fi
shift; n=$((n-1))
done
[ -n "$s" ] || { echo "entropy: no trusted sudo on this machine" >&2; exit 126; }
exec "$s" "$@""#;

/// The root side. `$1` is the nonce. Stdin after the begin marker: the script
/// SHA-256, the time limit, the script length, the number of files, three lines
/// for each file (SHA-256, path and name, the last two in base64), then the
/// script. Stdin stays open: when it closes, the controller stopped the run or
/// the connection is lost, and the script gets TERM and then KILL. `setsid`
/// gives the script a session without a terminal, also under a pty of `sudo`.
/// The end marker carries the exit code: a background process can hold the
/// output after the script ended.
const BOOT: &str = r#"n=$1
unset BASH_ENV ENV
umask 077
refuse() { printf 'entropy-refused-%s\n%s\n' "$n" "$1" >&2; exit 125; }
d=$(mktemp -d /run/entropy-root.XXXXXX 2>/dev/null) || d=$(mktemp -d /var/tmp/entropy-root.XXXXXX) || exit 125
c=
trap 'rm -rf "$d"' EXIT
trap '[ -n "$c" ] && kill -TERM "$c" 2>/dev/null; exit 143' HUP INT TERM
printf 'entropy-ready-%s\n' "$n" >&2
while IFS= read -r l; do [ "$l" = "entropy-begin-$n" ] && break; done
unset l
IFS= read -r want && IFS= read -r t && IFS= read -r size && IFS= read -r count || refuse 'entropy: the request did not arrive; nothing ran'
mkdir "$d/files" || exit 125
while [ "$count" -gt 0 ]; do
IFS= read -r sha && IFS= read -r p && IFS= read -r name || refuse 'entropy: the request did not arrive; nothing ran'
p=$(printf %s "$p" | base64 -d); name=$(printf %s "$name" | base64 -d)
[ -f "$p" ] && cat -- "$p" >"$d/files/$name" && [ "$(sha256sum <"$d/files/$name" | cut -c1-64)" = "$sha" ] || refuse "entropy: $p changed after the approval or cannot be read; nothing ran"
count=$((count-1))
done
head -c "$size" >"$d/script" || exit 125
exec 3<&0 </dev/null
[ "$(sha256sum <"$d/script" | cut -c1-64)" = "$want" ] || refuse 'entropy: the script did not arrive as approved; nothing ran'
cd /
printf 'entropy-start-%s\n' "$n" >&2
umask 022
PATH=/usr/local/sbin:/usr/local/bin:$PATH
ROOT_FILES="$d/files" setsid timeout -k 5 "$t" bash "$d/script" 3<&- &
c=$!
{ cat <&3; : >"$d/stop"; kill -s TERM "$c"; sleep 6; kill -s KILL -- "-$c"; } >/dev/null 2>&1 &
w=$!
wait "$c"
rc=$?
kill "$w" 2>/dev/null
# After a stop or a time limit, nothing of the group stays.
if [ -e "$d/stop" ] || [ "$rc" = 124 ] || [ "$rc" = 137 ]; then sleep 1; kill -s KILL -- "-$c" 2>/dev/null; fi
printf 'entropy-end-%s %s\n' "$n" "$rc" >&2
exit "$rc"
"#;

/// A command line that every login shell reads in the same way. None when a
/// word could be read differently.
pub(super) fn shell_line(words: &[&str]) -> Option<String> {
    words
        .iter()
        .map(|word| (!word.contains(['\'', '\\', '\0'])).then(|| format!("'{word}'")))
        .collect::<Option<Vec<_>>>()
        .map(|words| words.join(" "))
}

pub(super) fn base64(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(text)
}

/// How the command reaches the target.
pub(super) enum Via {
    Local {
        sudo: std::path::PathBuf,
    },
    /// `ssh` with all its options, up to and including the host.
    Ssh {
        program: std::path::PathBuf,
        args: Vec<String>,
        /// The paths where the target can have `sudo`.
        sudo: Vec<std::path::PathBuf>,
        trusted_only: bool,
    },
}

pub(super) struct Plan<'a> {
    pub via: Via,
    /// False when the login is root: no `sudo`, no password.
    pub sudo: bool,
    pub script: &'a str,
    pub script_sha: &'a str,
    /// (SHA-256, path on the target, name in `ROOT_FILES`).
    pub files: &'a [(String, String, String)],
    pub timeout: Duration,
}

#[derive(Debug, Default)]
pub(super) struct Output {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
    pub timed_out: bool,
    pub stopped: bool,
    /// The script ended and said so.
    pub ended: bool,
    /// Something still held the output after the script ended.
    pub background: bool,
}

#[derive(Debug)]
pub(super) enum Outcome {
    /// The script started. An exit code can be missing.
    Ran(Output),
    /// `sudo` wants a password and none was given. Nothing ran.
    NeedsPassword,
    /// `sudo` refused the password. Nothing ran.
    WrongPassword,
    /// The script did not start.
    NotStarted(String),
}

/// `accepted` is called once, when `sudo` accepted the password.
pub(super) fn run(
    plan: &Plan<'_>,
    password: Option<&Zeroizing<String>>,
    stopped: &dyn Fn() -> bool,
    accepted: &dyn Fn(),
) -> Outcome {
    if plan.sudo {
        // `-n` first: with a NOPASSWD rule the password is never sent.
        match attempt(plan, None, stopped, accepted) {
            Outcome::NeedsPassword => {}
            outcome => return outcome,
        }
        let Some(password) = password else {
            return Outcome::NeedsPassword;
        };
        return attempt(plan, Some(password), stopped, accepted);
    }
    attempt(plan, None, stopped, accepted)
}

fn command(program: &std::path::Path) -> Command {
    let mut command = Command::new(program);
    command.env_clear().env("LC_ALL", "C");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own group: `sudo` relays a signal only from outside its group.
        command.process_group(0);
    }
    command
}

#[derive(Default)]
struct Stream {
    bytes: Vec<u8>,
    truncated: bool,
    closed: bool,
    /// The last bytes, also past the limit: the end marker comes last.
    tail: Vec<u8>,
}

fn drain(mut pipe: impl Read + Send + 'static) -> Arc<Mutex<Stream>> {
    let shared = Arc::new(Mutex::new(Stream::default()));
    let sink = shared.clone();
    // Not joined: a process that the script left behind can hold the pipe open.
    std::thread::spawn(move || {
        let mut chunk = [0; 8192];
        loop {
            let read = pipe.read(&mut chunk);
            let mut sink = sink.lock().unwrap_or_else(|error| error.into_inner());
            match read {
                Ok(0) | Err(_) => {
                    sink.closed = true;
                    return;
                }
                Ok(count) => {
                    let keep = count.min(LIMIT - sink.bytes.len());
                    sink.bytes.extend_from_slice(&chunk[..keep]);
                    sink.tail.extend_from_slice(&chunk[..count]);
                    let cut = sink.tail.len().saturating_sub(256);
                    sink.tail.drain(..cut);
                    sink.truncated |= keep < count;
                }
            }
        }
    });
    shared
}

fn text(stream: &Arc<Mutex<Stream>>) -> String {
    let stream = stream.lock().unwrap_or_else(|error| error.into_inner());
    String::from_utf8_lossy(&stream.bytes).into_owned()
}

/// Close stdin, which ends the script on the root side, and wait a limited time.
/// A root process cannot be signalled, so this never waits without a limit.
#[cfg(unix)]
fn end(child: &mut Child, stdin: &UnixStream, started: bool) -> Option<std::process::ExitStatus> {
    let _ = stdin.shutdown(std::net::Shutdown::Write);
    if !started {
        // Nothing of the script runs: `sudo` or `ssh` itself can be ended.
        let _ = child.kill();
    }
    let deadline = Instant::now() + Duration::from_secs(if started { 12 } else { 2 });
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(not(unix))]
fn attempt(
    _: &Plan<'_>,
    _: Option<&Zeroizing<String>>,
    _: &dyn Fn() -> bool,
    _: &dyn Fn(),
) -> Outcome {
    Outcome::NotStarted(super::UNAVAILABLE.into())
}

/// Collect a child that did not end yet, without a wait here.
#[cfg(unix)]
fn reap(mut child: Child) {
    if !matches!(child.try_wait(), Ok(Some(_))) {
        std::thread::spawn(move || child.wait());
    }
}

/// The exit code in the end marker, when it arrived.
#[cfg(unix)]
fn end_code(stream: &Arc<Mutex<Stream>>, marker: &str) -> Option<i32> {
    let stream = stream.lock().unwrap_or_else(|error| error.into_inner());
    let tail = String::from_utf8_lossy(&stream.tail);
    let (_, rest) = tail.rsplit_once(marker)?;
    rest.split_once('\n')?.0.parse().ok()
}

#[cfg(unix)]
fn attempt(
    plan: &Plan<'_>,
    password: Option<&Zeroizing<String>>,
    stopped: &dyn Fn() -> bool,
    accepted: &dyn Fn(),
) -> Outcome {
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    let prompt = format!("entropy-password-{nonce}:");
    let ready = format!("entropy-ready-{nonce}\n");
    let refusal = format!("entropy-refused-{nonce}\n");
    let running = format!("entropy-start-{nonce}\n");
    let finished = format!("entropy-end-{nonce} ");
    let mut argv: Vec<String> = Vec::new();
    if plan.sudo {
        // `-k` ignores a cached ticket and stores none.
        argv.push("-k".into());
        match password {
            Some(_) => argv.extend(["-S".into(), "-p".into(), prompt.clone()]),
            None => argv.push("-n".into()),
        }
        argv.push("--".into());
    }
    argv.extend([
        "/bin/sh".into(),
        "-c".into(),
        LOADER.into(),
        base64(BOOT),
        nonce.clone(),
    ]);
    let mut command = match &plan.via {
        Via::Local { sudo } => {
            let mut command = if plan.sudo {
                command(sudo)
            } else {
                command(std::path::Path::new(&argv.remove(0)))
            };
            command.args(argv);
            command
        }
        Via::Ssh {
            program,
            args,
            sudo,
            trusted_only,
        } => {
            if plan.sudo {
                let mut pick = vec![
                    "/bin/sh".to_string(),
                    "-c".into(),
                    PICK.into(),
                    "entropy-sudo".into(),
                    u8::from(*trusted_only).to_string(),
                    sudo.len().to_string(),
                ];
                pick.extend(sudo.iter().map(|path| path.display().to_string()));
                pick.append(&mut argv);
                argv = pick;
            }
            let words: Vec<&str> = argv.iter().map(String::as_str).collect();
            let Some(remote) = shell_line(&words) else {
                return Outcome::NotStarted("The command cannot be sent to this target.".into());
            };
            let mut command = command(program);
            command.args(args).arg(remote);
            command
        }
    };
    // Everything that the root shell reads after it said that it is ready.
    let mut input = format!(
        "entropy-begin-{nonce}\n{}\n{}\n{}\n{}\n",
        plan.script_sha,
        plan.timeout.as_secs(),
        plan.script.len(),
        plan.files.len()
    );
    for (sha, path, name) in plan.files {
        input.push_str(&format!("{sha}\n{}\n{}\n", base64(path), base64(name)));
    }
    input.push_str(plan.script);
    let mut input = Some(input);
    // A socket, not a pipe: no other process can open it through /proc.
    let Ok((mut stdin, theirs)) = UnixStream::pair() else {
        return Outcome::NotStarted("The command could not start.".into());
    };
    let mut child = match command
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            return Outcome::NotStarted(format!("The command could not start: {error}"));
        }
    };
    drop(command);
    let stdout = drain(child.stdout.take().expect("piped"));
    let stderr = drain(child.stderr.take().expect("piped"));
    // Not before the prompt: a startup file of the login shell can read stdin.
    let mut unsent = password;
    let started = Instant::now();
    let mut script_sent: Option<Instant> = None;
    let mut ended: Option<(Instant, i32)> = None;
    let mut output = Output::default();
    let refused = |errors: &str| {
        password.is_some()
            && (errors.contains("Sorry, try again")
                || errors.contains("incorrect password")
                || errors.matches(&prompt).count() > 1)
    };
    let status = loop {
        let status = child.try_wait().ok().flatten();
        let errors = text(&stderr);
        if errors.contains(&prompt) {
            if let Some(password) = unsent.take() {
                // A failure shows as the exit of the command.
                let _ = stdin
                    .write_all(password.as_bytes())
                    .and_then(|()| stdin.write_all(b"\n"));
            }
        }
        if script_sent.is_none() && errors.contains(&ready) {
            script_sent = Some(Instant::now());
            // Hold a password only when `sudo` asked for it: a fingerprint or
            // another module can let `sudo` pass without it.
            if password.is_some() && unsent.is_none() {
                accepted();
            }
            if let (Ok(mut pipe), Some(input)) = (stdin.try_clone(), input.take()) {
                // Not joined: a root side that does not read must not block.
                std::thread::spawn(move || pipe.write_all(input.as_bytes()));
            }
        }
        if ended.is_none() {
            ended = end_code(&stderr, &finished).map(|code| (Instant::now(), code));
        }
        if let Some(status) = status {
            break Some(status);
        }
        if let Some((at, _)) = ended {
            // The script is done. Do not wait for what it left behind.
            if at.elapsed() >= PIPE_WAIT {
                break None;
            }
            std::thread::sleep(Duration::from_millis(20));
            continue;
        }
        if script_sent.is_none() && refused(&errors) {
            // End of input, so `sudo` does not try the next line.
            end(&mut child, &stdin, false);
            reap(child);
            return Outcome::WrongPassword;
        }
        let late = match script_sent {
            Some(at) => at.elapsed() >= plan.timeout + GRACE,
            None => started.elapsed() >= AUTH_WAIT,
        };
        if stopped() || late {
            output.stopped = !late;
            output.timed_out = late;
            break end(&mut child, &stdin, script_sent.is_some());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if ended.is_none() {
        ended = end_code(&stderr, &finished).map(|code| (Instant::now(), code));
    }
    let open = || {
        [&stdout, &stderr]
            .iter()
            .any(|stream| !stream.lock().map_or(true, |stream| stream.closed))
    };
    // Give the readers a moment to reach the end of the pipes.
    let deadline = match ended {
        Some((at, _)) => at + PIPE_WAIT,
        None => Instant::now() + Duration::from_secs(2),
    };
    while Instant::now() < deadline && open() {
        std::thread::sleep(Duration::from_millis(10));
    }
    let background = ended.is_some() && open();
    let _ = stdin.shutdown(std::net::Shutdown::Write);
    if status.is_none() && ended.is_some() {
        // The client waits for the holder of the output.
        let _ = child.kill();
    }
    reap(child);
    let errors = text(&stderr);
    output.ended = ended.is_some();
    output.background = background;
    output.exit_code = ended
        .map(|(_, code)| code)
        .or_else(|| status.and_then(|status| status.code()));
    output.truncated = [&stdout, &stderr]
        .iter()
        .any(|stream| stream.lock().is_ok_and(|stream| stream.truncated));
    output.stdout = text(&stdout);
    output.stderr = errors
        .replace(&ready, "")
        .replace(&running, "")
        .replace(&prompt, "");
    if let Some(at) = output.stderr.rfind(&finished) {
        let end = output.stderr[at..]
            .find('\n')
            .map_or(output.stderr.len(), |length| at + length + 1);
        output.stderr.replace_range(at..end, "");
    }
    // After the start marker, the text is the output of the script.
    if let Some(at) = errors.find(&refusal) {
        if errors.find(&running).is_none_or(|start| at < start) {
            return Outcome::NotStarted(errors[at + refusal.len()..].trim().to_owned());
        }
    }
    // A fast script can end before the loop saw the ready line.
    if script_sent.is_none() && !errors.contains(&ready) {
        if refused(&errors) {
            return Outcome::WrongPassword;
        }
        if plan.sudo
            && password.is_none()
            && !output.stopped
            && (errors.contains("password is required")
                || errors.contains("a terminal is required"))
        {
            return Outcome::NeedsPassword;
        }
        let why = if output.stopped {
            "The run was stopped before the script started.".to_string()
        } else if output.timed_out && unsent.is_some() {
            "sudo did not show the expected prompt, so the password was not sent.".to_string()
        } else if output.timed_out {
            "The login or sudo did not answer in time.".to_string()
        } else {
            format!("The script did not start. {}", output.stderr.trim())
        };
        return Outcome::NotStarted(why);
    }
    if output.exit_code == Some(124) {
        output.timed_out = true;
    }
    Outcome::Ran(output)
}

/// The flag of a running request: the Stop button sets it.
pub(super) type StopFlag = Arc<AtomicBool>;

pub(super) fn is_set(flag: &StopFlag) -> bool {
    flag.load(Ordering::SeqCst)
}
