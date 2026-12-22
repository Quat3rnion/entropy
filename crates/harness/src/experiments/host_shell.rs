//! M6.4: the pinned SSH restricted shell transport.
//!
//! One approved host grant runs one isolated command on one registered
//! pinned SSH worker, and nothing else. The controller never supplies an
//! address, a key or an SSH option: the connection facts come from the
//! registered host profile and the fixed fleet invocation, exactly like the
//! experiment worker transport. There is no deployment and no provisioning:
//! the run is a single remote shell script.
//!
//! On the host the command runs as the enrolled nonroot account under
//! mandatory bwrap isolation (no home, no host services, no sudo, no other
//! workspaces, no network, no GPU), inside one transient user scope that
//! hard-enforces the granted CPU, memory and task caps, with the disk cap as
//! a bounded private tmpfs plus a file-size limit. A remote watchdog requires a controller heartbeat and
//! kills the whole scope — descendants included, setsid or not — when the
//! heartbeat stops, the SSH connection closes, or the time budget ends. The
//! controller enforces cancellation and the same budget locally and kills the
//! SSH session, which the remote watchdog then closes out.
//!
//! The handoff is one bounded JSON line: a bounded result on success, and on
//! failure only a classified reason — never raw output. The parent
//! authorizes and audits; this module runs and reports.

use super::fleet::{registry, transport};
use super::*;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The largest command text a grant may run.
const MAX_COMMAND: usize = 64 * 1024;
/// The display tail kept per stream in a returned result, bytes.
const MAX_TAIL: usize = 64 * 1024;
/// The largest single handoff line the controller reads.
const MAX_LINE: usize = 512 * 1024;
/// The largest time budget a grant may hold: seven days, like the GPU budget.
const MAX_BUDGET_SEC: i64 = 604_800;
/// How often the controller proves it is alive to the remote watchdog.
const PING_EVERY: Duration = Duration::from_secs(15);
/// How often the drive loop re-checks cancellation.
const CANCEL_EVERY: Duration = Duration::from_millis(500);
/// The polling tick of the drive loop.
const TICK: Duration = Duration::from_millis(200);
/// Cancellation before or during the run.
const CANCELLED: &str = "The restricted shell run was cancelled.";
/// The local enforcement of the granted time budget.
const TIMEOUT: &str = "The restricted command exceeded its time budget.";
/// The SSH session ended without a handoff.
const DISCONNECTED: &str = "The SSH connection closed before the host handed off.";
/// The handoff is missing, malformed or unreadable.
const NO_RESULT: &str = "The restricted host returned no result.";
/// The handoff exceeded the read cap.
const SIZE_CAP: &str = "The restricted host result exceeded the size cap.";

/// The resource caps a grant may carry. Resources are explicit, never
/// implicit, exactly like the enrollment that precedes them.
const RESOURCE_CAPS: [&str; 4] = ["cpus", "memory_mb", "disk_mb", "pids"];

/// One validated approval: the exact binding this transport may run.
struct Approval {
    id: String,
    account: String,
    budget_sec: i64,
    caps: BTreeMap<String, u64>,
}

fn account_ok(name: &str) -> bool {
    !name.is_empty()
        && !name.eq_ignore_ascii_case("root")
        && name.bytes().any(|b| b.is_ascii_alphabetic())
        && name.len() <= 64
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn text_ok(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 128
        && !text.contains('\0')
        && text.bytes().all(|b| b >= 0x20 && b != 0x7f)
}

fn validate_grant(grant: &Value) -> Result<Approval, String> {
    let id = field(grant, "id")?;
    if id.len() > 128 || !id.bytes().all(|b| b >= 0x20 && b != 0x7f) {
        return Err("Invalid host grant.".into());
    }
    let account = field(grant, "account")?;
    if !account_ok(account) {
        return Err("Invalid host account.".into());
    }
    let task = field(grant, "task")?;
    if !text_ok(task) {
        return Err("Invalid host task.".into());
    }
    let expires = grant["expires"]
        .as_i64()
        .ok_or("Invalid host grant expiry.")?;
    let now = Utc::now().timestamp();
    if expires <= now {
        return Err("This grant has expired.".into());
    }
    let mut budget = expires - now;
    if let Some(duration) = grant.get("duration_sec") {
        if !duration.is_null() {
            let duration = duration
                .as_i64()
                .filter(|s| (1..=MAX_BUDGET_SEC).contains(s))
                .ok_or("Invalid host duration.")?;
            budget = budget.min(duration);
        }
    }
    if budget < 1 {
        return Err("This grant has no time budget.".into());
    }
    let mut caps = BTreeMap::new();
    match grant.get("resources") {
        None | Some(Value::Null) => {}
        Some(value) => {
            let object = value.as_object().ok_or("Resources must be an object.")?;
            for (key, amount) in object {
                if !RESOURCE_CAPS.contains(&key.as_str()) {
                    return Err("Unknown resource.".into());
                }
                let amount = amount
                    .as_u64()
                    .filter(|s| (1..=4_294_967_295).contains(s))
                    .ok_or("Invalid resource.")?;
                caps.insert(key.clone(), amount);
            }
        }
    }
    Ok(Approval {
        id: id.to_string(),
        account: account.to_string(),
        budget_sec: budget.min(MAX_BUDGET_SEC),
        caps,
    })
}

fn validate_command(command: &str) -> Result<String, String> {
    if command.is_empty() || command.len() > MAX_COMMAND || command.contains('\0') {
        return Err("Invalid host command.".into());
    }
    Ok(command.to_string())
}

/// One outcome of reading the handoff line.
enum Handoff {
    Line(String),
    Closed,
    Failed,
    TooLarge,
}

/// Read exactly one line from the SSH client's stdout, capped. The thread
/// ends after its first message; the driver kills the session otherwise.
fn spawn_reader(
    stdout: std::process::ChildStdout,
    sender: mpsc::Sender<Handoff>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stdout);
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            match reader.read(&mut byte) {
                Ok(0) => {
                    let _ = sender.send(Handoff::Closed);
                    return;
                }
                Ok(_) => {}
                Err(_) => {
                    let _ = sender.send(Handoff::Failed);
                    return;
                }
            }
            if byte[0] == b'\n' {
                let _ = sender.send(Handoff::Line(String::from_utf8_lossy(&line).to_string()));
                return;
            }
            line.push(byte[0]);
            if line.len() > MAX_LINE {
                let _ = sender.send(Handoff::TooLarge);
                return;
            }
        }
    })
}

const MODEL_OUTPUT: usize = 32 * 1024;

/// What a command result shows a model: redacted and bounded. It redacts
/// first, so that the cut cannot leave a part of a secret.
pub(in crate::experiments) fn model_output(mut result: Value) -> Value {
    for (key, flag) in [
        ("output", "truncated"),
        ("stdout", "stdout_truncated"),
        ("stderr", "stderr_truncated"),
    ] {
        let Some(text) = result[key].as_str() else {
            continue;
        };
        let text = crate::traces::TraceStore::redact(text);
        let mut end = text.len().min(MODEL_OUTPUT);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        result[key] = json!(&text[..end]);
        if end < text.len() {
            result[flag] = json!(true);
        }
    }
    result
}

fn decode_tail(value: &Value) -> Result<(String, bool), String> {
    let text = value.as_str().ok_or(NO_RESULT)?;
    if text.is_empty() {
        return Ok((String::new(), false));
    }
    let bytes = STANDARD.decode(text).map_err(|_| NO_RESULT)?;
    let truncated = bytes.len() > MAX_TAIL;
    let bytes = if truncated {
        &bytes[..MAX_TAIL]
    } else {
        &bytes[..]
    };
    Ok((String::from_utf8_lossy(bytes).to_string(), truncated))
}

/// Map one remote refusal to static text: the reason class only, never the
/// raw output. Unknown slugs are refused generically.
fn reason(error: &Value, code: &Value) -> String {
    match error.as_str().unwrap_or("") {
        "no-scratch-root" => "The restricted host has no private scratch directory.".to_string(),
        "root-account" => "The restricted account is root.".to_string(),
        "tools-unavailable" => "The restricted host is missing a required tool.".to_string(),
        "bwrap-unavailable" => {
            "The restricted host cannot run bwrap; the run is refused.".to_string()
        }
        "launch-failed" => "The restricted host could not start the isolated run.".to_string(),
        "disconnected" => DISCONNECTED.to_string(),
        "heartbeat-lost" => {
            "The host watchdog stopped the run after losing the controller heartbeat.".to_string()
        }
        "time-budget-exceeded" => TIMEOUT.to_string(),
        "exit" => {
            let code = code.as_i64().unwrap_or(0);
            format!("The restricted command exited with code {code}.")
        }
        _ => "The restricted host refused the run.".to_string(),
    }
}

fn parse_handoff(line: &str, worker: &str, account: &str, grant_id: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(line).map_err(|_| NO_RESULT)?;
    match value["ok"].as_i64() {
        Some(1) => {
            if value["code"].as_i64() != Some(0) {
                return Err(NO_RESULT.into());
            }
            let (stdout, stdout_truncated) = decode_tail(&value["stdout"])?;
            let (stderr, stderr_truncated) = decode_tail(&value["stderr"])?;
            Ok(json!({
                "worker": worker,
                "account": account,
                "grant": grant_id,
                "code": 0,
                "stdout": stdout,
                "stderr": stderr,
                "stdout_truncated": stdout_truncated,
                "stderr_truncated": stderr_truncated,
            }))
        }
        Some(0) => Err(reason(&value["error"], &value["code"])),
        _ => Err(NO_RESULT.into()),
    }
}

/// The remote script: one fail-closed preflight, one isolated scoped run,
/// one watchdog, one bounded handoff. Every dynamic value is single-quote
/// escaped; nothing here is caller shell text except the command itself.
fn remote_script(run: &str, budget: i64, caps: &BTreeMap<String, u64>, command: &str) -> String {
    let q = transport::shquote;

    let mut props = String::new();
    if let Some(mb) = caps.get("memory_mb") {
        props.push_str(&format!(" -p MemoryMax={mb}M"));
    }
    if let Some(cpus) = caps.get("cpus") {
        props.push_str(&format!(" -p CPUQuota={}%", (*cpus).min(65_536) * 100));
    }
    if let Some(pids) = caps.get("pids") {
        props.push_str(&format!(" -p TasksMax={pids}"));
    }
    // The isolated payload: a minimal bwrap root with only the system
    // trees, a clean environment and the work directory writable. No home,
    // no host services, no sudo, no other workspaces, no network, no GPU.
    let bytes = caps
        .get("disk_mb")
        .copied()
        .unwrap_or(256)
        .saturating_mul(1024 * 1024);
    let payload = format!(
        "prlimit --fsize={bytes} -- \
bwrap --unshare-all --unshare-user --disable-userns --new-session \
--size {bytes} --tmpfs / --ro-bind-try /usr /usr --ro-bind-try /bin /bin --ro-bind-try /lib /lib \
--ro-bind-try /lib64 /lib64 --ro-bind-try /etc/ld.so.cache /etc/ld.so.cache \
--ro-bind-try /etc/passwd /etc/passwd --ro-bind-try /etc/group /etc/group \
--dev /dev --proc /proc --dir /tmp --dir {} --chdir {} \
--clearenv --setenv PATH /usr/bin:/bin --setenv HOME /tmp --setenv TMPDIR /tmp \
/bin/sh -c {}",
        "\"$BASE/work\"",
        "\"$BASE/work\"",
        q(command)
    );
    // The scope shell: run the payload, record its exit code, and keep one
    // self-deadline killer alive inside the scope as a last resort.
    let inner = format!(
        "umask 077; cd {} 2>/dev/null || {{ printf '70\\n' > {}; exit 0; }}; \
( sleep {}; systemctl --user kill -s KILL {}.scope >/dev/null 2>&1 ) & SELF=$!; \
{} > {} 2> {}; printf '%s\\n' \"$?\" > {}; kill $SELF 2>/dev/null; exit 0",
        "\"$BASE/work\"",
        "\"$BASE/rc\"",
        budget.saturating_add(30),
        q(&format!("entropy-hostshell-{run}")),
        payload,
        "\"$BASE/out\"",
        "\"$BASE/err\"",
        "\"$BASE/rc\"",
    );
    let mut script = String::new();
    script.push_str("PATH=/usr/bin:/bin; export PATH\n");
    script.push_str("umask 077\n");
    // A dropped SSH session sends SIGHUP to the session; the watchdog must
    // survive it long enough to close the scope out. The real SSH stdin is
    // kept on fd 3: a backgrounded command's fd 0 is /dev/null when job
    // control is off, so the heartbeat reader must read the dup instead.
    script.push_str("trap '' HUP\n");
    script.push_str("exec 3<&0\n");
    script.push_str(&format!("RUN={}\n", q(run)));
    script.push_str(": \"${ENTROPY_SCRATCH:=$HOME/.local/state/entropy-fleet}\"\n");
    script.push_str("BASE=$ENTROPY_SCRATCH/host-shell/$RUN\nexport BASE\n");
    script.push_str("OUT=$BASE/out\nERR=$BASE/err\nRC=$BASE/rc\n");
    script.push_str("HB=$BASE/hb\nDISC=$BASE/disconnected\nLF=$BASE/launch-failed\n");
    script.push_str("UNIT=entropy-hostshell-$RUN\n");
    script.push_str("TAIL=65536\nHBGAP=60\n");
    script.push_str(
        "kill_tree() { systemctl --user kill -s KILL \"$UNIT.scope\" >/dev/null 2>&1; \
kill -9 \"$LPID\" 2>/dev/null; }\n",
    );
    script.push_str(
        "mkdir -p \"$ENTROPY_SCRATCH\" && [ -O \"$ENTROPY_SCRATCH\" ] && \
[ -z \"$(find \"$ENTROPY_SCRATCH\" -maxdepth 0 -perm /022)\" ] || { \
printf '{\"ok\":0,\"error\":\"no-scratch-root\"}\\n'; exit 64; }\n",
    );
    script.push_str(
        "for t in find bwrap prlimit systemctl systemd-run base64 tail wc tr date sleep cat rm id; do \
command -v \"$t\" >/dev/null 2>&1 || { rm -rf \"$BASE\" 2>/dev/null; \
printf '{\"ok\":0,\"error\":\"tools-unavailable\"}\\n'; exit 66; }; done\n",
    );
    script.push_str(
        "[ \"$(id -u)\" -ne 0 ] || { rm -rf \"$BASE\" 2>/dev/null; \
printf '{\"ok\":0,\"error\":\"root-account\"}\\n'; exit 65; }\n",
    );
    // The probe mirrors the payload's own root layout: a working sandbox
    // needs the namespace flags, a tmpfs root and the system trees bound.
    // The dynamic loader trees are part of that: an unbound interpreter is
    // an exec failure, not a missing tool.
    script.push_str(
        "bwrap --unshare-all --unshare-user --disable-userns --new-session \
--tmpfs / --ro-bind-try /usr /usr --ro-bind-try /bin /bin \
--ro-bind-try /lib /lib --ro-bind-try /lib64 /lib64 /bin/sh -c \"exit 0\" \
>/dev/null 2>&1 || { rm -rf \"$BASE\" 2>/dev/null; \
printf '{\"ok\":0,\"error\":\"bwrap-unavailable\"}\\n'; exit 67; }\n",
    );
    script.push_str(
        "mkdir -p \"$BASE/work\" || { rm -rf \"$BASE\" 2>/dev/null; \
printf '{\"ok\":0,\"error\":\"no-scratch-root\"}\\n'; exit 64; }\n",
    );
    // A crashed earlier run may have left state behind; the watchdog must
    // only ever see files this run wrote.
    script.push_str("rm -f \"$RC\" \"$LF\" \"$DISC\" \"$HB\" \"$OUT\" \"$ERR\"\n");
    script.push_str("START=$(date +%s)\n");
    script.push_str(&format!("DEADLINE=$((START + {budget}))\n"));
    script.push_str(
        "date +%s > \"$HB\" || { rm -rf \"$BASE\" 2>/dev/null; \
printf '{\"ok\":0,\"error\":\"no-scratch-root\"}\\n'; exit 64; }\n",
    );
    // One transient user scope carries the run and its hard caps. The
    // launcher records a failure when the scope produced no handoff code.
    script.push_str("(\n");
    script.push_str(&format!(
        "  systemd-run --user --quiet --scope --collect --unit=\"$UNIT\"{props} -- /bin/sh -c {}\n",
        q(&inner)
    ));
    script.push_str("  code=$?\n");
    script.push_str("  [ -f \"$RC\" ] || printf '%s\\n' \"$code\" > \"$LF\"\n");
    script.push_str(") &\nLPID=$!\n");
    // The heartbeat reader: every controller ping refreshes the beat; end of
    // input means the SSH session is gone. It reads the fd-3 dup of stdin.
    script.push_str(
        "( while IFS= read -r _ping <&3; do date +%s > \"$HB\" 2>/dev/null; done; \
printf '1\\n' > \"$DISC\" ) &\n",
    );
    script.push_str(
        "while :; do\n\
  if [ -f \"$RC\" ]; then break; fi\n\
  if [ -f \"$LF\" ]; then rm -rf \"$BASE\" 2>/dev/null; \
printf '{\"ok\":0,\"error\":\"launch-failed\"}\\n'; exit 71; fi\n\
  if [ -f \"$DISC\" ]; then kill_tree; rm -rf \"$BASE\" 2>/dev/null; \
printf '{\"ok\":0,\"error\":\"disconnected\"}\\n'; exit 72; fi\n\
  NOW=$(date +%s)\n\
  LAST=$(cat \"$HB\" 2>/dev/null)\n\
  case \"$LAST\" in ''|*[!0-9]*) LAST=$NOW;; esac\n\
  if [ $((NOW - LAST)) -gt $HBGAP ]; then kill_tree; rm -rf \"$BASE\" 2>/dev/null; \
printf '{\"ok\":0,\"error\":\"heartbeat-lost\"}\\n'; exit 73; fi\n\
  if [ \"$NOW\" -ge \"$DEADLINE\" ]; then kill_tree; rm -rf \"$BASE\" 2>/dev/null; \
printf '{\"ok\":0,\"error\":\"time-budget-exceeded\"}\\n'; exit 74; fi\n\
  sleep 1\n\
done\n",
    );
    script.push_str("wait \"$LPID\" 2>/dev/null\n");
    script.push_str("CODE=$(cat \"$RC\" 2>/dev/null)\n");
    script.push_str("case \"$CODE\" in ''|*[!0-9]*) CODE=70;; esac\n");
    script.push_str(
        "if [ \"$CODE\" -ne 0 ]; then rm -rf \"$BASE\" 2>/dev/null; \
printf '{\"ok\":0,\"error\":\"exit\",\"code\":%s}\\n' \"$CODE\"; exit 70; fi\n",
    );
    // The payload exited zero; close out any descendant the command left in
    // the scope before reporting.
    script.push_str("kill_tree\n");
    script.push_str(
        "OSZ=$(wc -c < \"$OUT\" 2>/dev/null | tr -dc '0-9'); [ -n \"$OSZ\" ] || OSZ=0\n\
ESZ=$(wc -c < \"$ERR\" 2>/dev/null | tr -dc '0-9'); [ -n \"$ESZ\" ] || ESZ=0\n\
OT=0; [ \"$OSZ\" -le \"$TAIL\" ] || OT=1\n\
ET=0; [ \"$ESZ\" -le \"$TAIL\" ] || ET=1\n\
printf '{\"ok\":1,\"code\":0,\"stdout\":\"%s\",\"stderr\":\"%s\",\"otail\":%s,\"etal\":%s}\\n' \
\"$(tail -c \"$TAIL\" \"$OUT\" 2>/dev/null | base64 | tr -d '\\n')\" \
\"$(tail -c \"$TAIL\" \"$ERR\" 2>/dev/null | base64 | tr -d '\\n')\" \"$OT\" \"$ET\"\n\
rm -rf \"$BASE\"\n\
exit 0\n",
    );
    script
}

/// Run one approved host grant on one registered pinned SSH worker.
pub(super) fn execute(
    c: &Controller,
    worker: &str,
    grant: &Value,
    command: &str,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<Value, String> {
    if !registry::valid_id(worker) {
        return Err("Invalid worker id.".into());
    }
    if let Some(bound) = grant.get("worker").and_then(Value::as_str) {
        if bound != worker {
            return Err("The grant does not bind this worker.".into());
        }
    }
    let approval = validate_grant(grant)?;
    let command = validate_command(command)?;
    // The caller must still hold the task before any effect.
    if cancelled() {
        return Err(CANCELLED.into());
    }
    let root = c.dir.join("experiments").join("fleet");
    let settings = registry::load_settings(&root)?;
    let workers = registry::load(&root)?;
    let record = workers
        .get(worker)
        .ok_or_else(|| format!("Worker {worker} is not registered."))?;
    if record.kind != registry::WorkerKind::Ssh {
        return Err("Host shells require a pinned SSH worker.".into());
    }
    let host = record
        .host
        .as_deref()
        .ok_or("Host shells require a pinned SSH worker.")?;
    let profile = transport::resolve_ssh_profile(&c.dir, host)?;
    if profile.user != approval.account {
        return Err("The grant account does not match the pinned SSH profile.".into());
    }
    let run = uuid::Uuid::new_v4().to_string();
    let scratch = record.scratch.as_ref().map_or_else(
        || format!("\"$HOME\"/{}", transport::HOME_SCRATCH),
        |path| transport::shquote(&path.display().to_string()),
    );
    let script = format!(
        "ENTROPY_SCRATCH={scratch}\n{}",
        remote_script(&run, approval.budget_sec, &approval.caps, &command)
    );
    let known_hosts = root.join("known_hosts");
    transport::write_known_hosts(&known_hosts, &profile)?;
    let remote = transport::bash_remote(&script);
    let args = transport::ssh_launch_args(&profile, &settings, &known_hosts, &remote);
    let mut child = transport::ssh_command(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Could not spawn the pinned SSH client.".to_string())?;
    let mut stdin = child.stdin.take().ok_or("Could not open the SSH input.")?;
    let stdout = child
        .stdout
        .take()
        .ok_or("Could not open the SSH output.")?;
    let (sender, receiver) = mpsc::channel();
    let reader = spawn_reader(stdout, sender);
    let deadline = Instant::now() + Duration::from_secs(approval.budget_sec as u64);
    let mut beat = Instant::now();
    let mut last_cancel = Instant::now() - CANCEL_EVERY;
    let outcome = loop {
        if last_cancel.elapsed() >= CANCEL_EVERY {
            last_cancel = Instant::now();
            if cancelled() {
                break Err(CANCELLED.to_string());
            }
        }
        if Instant::now() >= deadline {
            break Err(TIMEOUT.to_string());
        }
        if beat.elapsed() >= PING_EVERY {
            if stdin
                .write_all(b"hb\n")
                .and_then(|_| stdin.flush())
                .is_err()
            {
                break Err(DISCONNECTED.to_string());
            }
            beat = Instant::now();
        }
        match receiver.recv_timeout(TICK) {
            Ok(Handoff::Line(line)) => {
                break parse_handoff(&line, worker, &approval.account, &approval.id)
            }
            Ok(Handoff::TooLarge) => break Err(SIZE_CAP.into()),
            Ok(Handoff::Closed) => break Err(DISCONNECTED.into()),
            Ok(Handoff::Failed) => break Err("Could not read the restricted host result.".into()),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break Err(DISCONNECTED.into()),
        }
    };
    // Cleanup: close the session, reap it, and join the reader. The remote
    // watchdog closes the host side out when it sees the session end.
    drop(stdin);
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader.join();
    outcome
}
#[cfg(test)]
mod tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use std::io::BufRead;
    use std::path::PathBuf;
    use std::process::Command;

    // ------------------------------------------------------------- fixtures

    fn write_exec(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    /// A controller with one registered pinned SSH worker `w-test` on host
    /// profile `host-test`, whose profile user is `user`. The fleet settings
    /// point `ssh_bin` at a fixture script that logs its argv to `log` and
    /// then prints the file `canned` (created by the test) as the handoff.
    struct Fixture {
        c: Controller,
        log: PathBuf,
        canned: PathBuf,
    }

    fn ssh_fixture(name: &str, user: &str, behavior: &str) -> Fixture {
        let dir = Controller::scratch(name);
        let c = Controller::open_fixture(&dir, 1).unwrap();
        let root = dir.join("experiments").join("fleet");
        let mut workers = BTreeMap::new();
        workers.insert(
            "w-test".to_string(),
            registry::parse_record(&json!({"id": "w-test", "kind": "ssh", "host": "host-test"}))
                .unwrap(),
        );
        registry::save(&root, &workers).unwrap();
        // The pinned host profile store. The controller already opens it;
        // IF NOT EXISTS keeps the fixture idempotent either way.
        let db = rusqlite::Connection::open_with_flags(
            dir.join("hosts.db"),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_CREATE,
        )
        .unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS hosts(id TEXT PRIMARY KEY, data TEXT NOT NULL)",
        )
        .unwrap();
        db.execute(
            "INSERT INTO hosts VALUES('host-test', ?1)",
            rusqlite::params![json!({
                "address": "127.0.0.1",
                "user": user,
                "port": 2222,
                "key_ref": "k-test",
                "pin": {
                    "fingerprint": format!("SHA256:{}", "A".repeat(43)),
                    "key": "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAI",
                },
            })
            .to_string()],
        )
        .unwrap();
        drop(db);
        // The profile key, owner-only.
        let keys = dir.join("ssh-keys");
        std::fs::create_dir_all(&keys).unwrap();
        let key = keys.join("k-test");
        std::fs::write(&key, b"fixture-key").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
        // The fixture SSH client: log every argv entry NUL-separated (the
        // remote script carries newlines), drain stdin like the real client,
        // then run the scripted behavior. The canned handoff file lives next
        // to the script, which finds it through its own path.
        let bin = dir.join("ssh-fixture");
        write_exec(
            &bin,
            &format!(
                "here=$(dirname \"$0\")\n\
                 for a in \"$@\"; do printf '%s\\000' \"$a\"; done > \"$here/ssh-argv.bin\"\n\
                 cat > /dev/null 2>&1 &\n\
                 {behavior}"
            ),
        );
        let mut settings = registry::Settings::default();
        settings.ssh_bin = Some(bin);
        registry::save_settings(&root, &settings).unwrap();
        let canned = dir.join("canned-handoff");
        std::fs::write(&canned, b"").unwrap();
        Fixture {
            c,
            log: dir.join("ssh-argv.bin"),
            canned,
        }
    }

    /// The standard successful handoff: one line, exit zero, `hello` on
    /// stdout, nothing on stderr.
    fn ok_handoff() -> Value {
        json!({
            "ok": 1, "code": 0,
            "stdout": "aGVsbG8=", "stderr": "",
            "otail": 0, "etal": 0,
        })
    }

    fn grant(account: &str, expires: i64, resources: Value) -> Value {
        json!({
            "id": "11111111-2222-3333-4444-555555555555",
            "project": "proj", "card": "card-1", "task": "build",
            "worker": "w-test", "principal": "user-1", "account": account,
            "duration_sec": 600, "expires": expires, "resources": resources,
            "registration": "reg-1", "issuer": "owner-1", "delegated": false,
            "created_at": "2026-01-01T00:00:00Z",
        })
    }

    fn future() -> i64 {
        Utc::now().timestamp() + 3600
    }

    fn run(
        f: &Fixture,
        grant: &Value,
        command: &str,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Value, String> {
        execute(&f.c, "w-test", grant, command, cancelled)
    }

    // --------------------------------------------------------------- tests

    #[test]
    fn invalid_grants_are_refused_before_any_connection() {
        let f = ssh_fixture("hostshell-grants", "lab", "exit 0");
        let resources = json!({"cpus": 1, "memory_mb": 2048, "disk_mb": 512, "pids": 64});
        // Expired.
        let mut g = grant("lab", Utc::now().timestamp() - 1, resources.clone());
        let err = run(&f, &g, "true", &mut || false).unwrap_err();
        assert!(err.contains("expired"), "{err}");
        // Root is never a restricted account, whatever the case.
        for account in ["root", "ROOT"] {
            let err = run(
                &f,
                &grant(account, future(), resources.clone()),
                "true",
                &mut || false,
            )
            .unwrap_err();
            assert!(err.contains("account"), "{err}");
        }
        // Unknown and out-of-range resources do not exist.
        let err = run(
            &f,
            &grant("lab", future(), json!({"gpu": 1})),
            "true",
            &mut || false,
        )
        .unwrap_err();
        assert!(err.contains("resource"), "{err}");
        let err = run(
            &f,
            &grant("lab", future(), json!({"cpus": 0})),
            "true",
            &mut || false,
        )
        .unwrap_err();
        assert!(err.contains("resource"), "{err}");
        // The task binding is required, and the grant binds one worker.
        let mut g = grant("lab", future(), resources.clone());
        g.as_object_mut().unwrap().remove("task");
        assert!(
            run(&f, &g, "true", &mut || false).is_err(),
            "a taskless grant ran"
        );
        let mut g = grant("lab", future(), resources.clone());
        g["worker"] = json!("w-other");
        let err = run(&f, &g, "true", &mut || false).unwrap_err();
        assert!(err.contains("worker"), "{err}");
        // The command must be real text.
        assert!(run(
            &f,
            &grant("lab", future(), resources.clone()),
            "",
            &mut || false
        )
        .is_err());
        assert!(
            run(&f, &grant("lab", future(), resources), "a\0b", &mut || {
                false
            })
            .is_err()
        );
        // Nothing connected: the refusal happens before any effect.
        assert!(!f.log.exists(), "a refused grant still connected");
    }

    #[test]
    fn the_worker_must_be_a_registered_pinned_ssh_worker_matching_the_account() {
        // An unregistered worker.
        let f = ssh_fixture("hostshell-worker", "lab", "exit 0");
        let mut g = grant("lab", future(), json!({}));
        g.as_object_mut().unwrap().remove("worker");
        let err = execute(&f.c, "ghost", &g, "true", &mut || false).unwrap_err();
        assert!(err.contains("not registered"), "{err}");
        // A non-SSH worker is not a pinned restricted shell.
        let root = f.c.dir.join("experiments").join("fleet");
        let mut workers = registry::load(&root).unwrap();
        workers.insert(
            "w-out".to_string(),
            registry::parse_record(&json!({
                "id": "w-out", "kind": "outbound", "token": "t".repeat(32)
            }))
            .unwrap(),
        );
        registry::save(&root, &workers).unwrap();
        g["worker"] = json!("w-out");
        let err = execute(&f.c, "w-out", &g, "true", &mut || false).unwrap_err();
        assert!(err.contains("SSH"), "{err}");
        // The account must match the registered profile user, exactly.
        let err = run(
            &f,
            &grant("someone-else", future(), json!({})),
            "true",
            &mut || false,
        )
        .unwrap_err();
        assert!(err.contains("account"), "{err}");
        assert!(!f.log.exists(), "an unmatched account still connected");
    }

    #[test]
    fn a_successful_run_returns_a_bounded_result_over_pinned_options_only() {
        let f = ssh_fixture("hostshell-ok", "lab", r#"cat "$here/canned-handoff""#);
        std::fs::write(&f.canned, format!("{}\n", ok_handoff())).unwrap();
        let g = grant(
            "lab",
            future(),
            json!({"cpus": 1, "memory_mb": 2048, "disk_mb": 512, "pids": 64}),
        );
        let result = run(&f, &g, "echo hello", &mut || false).expect("a bounded success");
        assert_eq!(result["stdout"], json!("hello"));
        assert_eq!(result["stderr"], json!(""));
        assert_eq!(result["stdout_truncated"], json!(false));
        assert_eq!(result["stderr_truncated"], json!(false));
        assert_eq!(result["code"], json!(0));
        assert_eq!(result["worker"], json!("w-test"));
        assert_eq!(result["account"], json!("lab"));
        assert_eq!(result["grant"], g["id"]);
        // The invocation is the fixed one: pinned options, no caller input.
        let raw = std::fs::read(&f.log).unwrap();
        let mut fields: Vec<String> = raw
            .split(|b| *b == 0)
            .filter(|f| !f.is_empty())
            .map(|f| String::from_utf8_lossy(f).to_string())
            .collect();
        let remote = fields.pop().expect("a remote command");
        let joined = fields.join(" ");
        for required in [
            "-F /dev/null",
            "GlobalKnownHostsFile=/dev/null",
            "IdentityAgent=none",
            "ForwardAgent=no",
            "ControlMaster=no",
            "HostKeyAlgorithms=ssh-ed25519",
            "BatchMode=yes",
            "StrictHostKeyChecking=yes",
            "IdentitiesOnly=yes",
            "UserKnownHostsFile=",
            "-p 2222",
            "-T",
            "lab@127.0.0.1",
        ] {
            assert!(
                joined.contains(required),
                "missing {required:?} in {joined}"
            );
        }
        // The remote command is one typed shell script, never a deploy.
        assert!(remote.starts_with("/bin/sh -c "), "{remote}");
        assert!(!joined.contains("install -d"), "a deployment ran");
        assert!(!joined.contains("entropy-experiment-worker"), "{joined}");
        // The script isolates and enforces: bwrap, caps, watchdog, kill.
        for required in [
            "bwrap --unshare-all --unshare-user --disable-userns --new-session",
            "--tmpfs /",
            "--clearenv",
            "--setenv PATH /usr/bin:/bin",
            "prlimit --fsize=536870912",
            "-p MemoryMax=2048M",
            "-p CPUQuota=100%",
            "-p TasksMax=64",
            "systemd-run --user --quiet --scope",
            "kill -s KILL",
            "base64",
        ] {
            assert!(
                remote.contains(required),
                "missing {required:?} in the script"
            );
        }
        assert!(!remote.contains("sudo"), "sudo leaked into the script");
        // The command text travels single-quote escaped, verbatim.
        assert!(
            remote.contains(&transport::shquote("echo hello")),
            "{remote}"
        );
    }

    #[test]
    fn remote_failures_never_carry_raw_output() {
        let f = ssh_fixture("hostshell-fail", "lab", r#"cat "$here/canned-handoff""#);
        let g = grant("lab", future(), json!({}));
        std::fs::write(&f.canned, "{\"ok\":0,\"error\":\"exit\",\"code\":3}\n").unwrap();
        let err = run(&f, &g, "false", &mut || false).unwrap_err();
        assert!(err.contains("code 3"), "{err}");
        assert!(!err.contains("RAW"), "{err}");
        for (slug, needle) in [
            ("heartbeat-lost", "heartbeat"),
            ("disconnected", "closed"),
            ("bwrap-unavailable", "bwrap"),
            ("no-scratch-root", "scratch"),
            ("tools-unavailable", "tool"),
            ("launch-failed", "start"),
            ("root-account", "root"),
            ("time-budget-exceeded", "budget"),
            ("something-new", "refused"),
        ] {
            std::fs::write(&f.canned, format!("{{\"ok\":0,\"error\":\"{slug}\"}}\n")).unwrap();
            let err = run(&f, &g, "true", &mut || false).unwrap_err();
            assert!(err.contains(needle), "{slug} mapped to {err:?}");
        }
        // A malformed or absent handoff is never raw output either.
        std::fs::write(&f.canned, "not json at all\n").unwrap();
        let err = run(&f, &g, "true", &mut || false).unwrap_err();
        assert_eq!(err, NO_RESULT);
        std::fs::write(&f.canned, b"").unwrap();
        assert_eq!(
            run(&f, &g, "true", &mut || false).unwrap_err(),
            DISCONNECTED
        );
    }

    #[test]
    fn oversized_handoffs_are_refused() {
        let f = ssh_fixture("hostshell-big", "lab", r#"cat "$here/canned-handoff""#);
        let g = grant("lab", future(), json!({}));
        std::fs::write(&f.canned, format!("{}x{}\n", "x".repeat(MAX_LINE), "y")).unwrap();
        let err = run(&f, &g, "true", &mut || false).unwrap_err();
        assert_eq!(err, SIZE_CAP);
    }

    #[test]
    fn cancellation_stops_the_run_before_handoff() {
        let f = ssh_fixture("hostshell-cancel", "lab", "sleep 5");
        let g = grant("lab", future(), json!({}));
        let mut calls = 0;
        let start = Instant::now();
        let err = run(&f, &g, "sleep 30", &mut || {
            calls += 1;
            calls > 2
        })
        .unwrap_err();
        assert_eq!(err, CANCELLED);
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "cancellation took too long"
        );
        // The run did start and the session was killed, not awaited.
        assert!(f.log.exists(), "the cancelled run never invoked SSH");
    }

    #[test]
    fn the_time_budget_is_enforced_locally() {
        let f = ssh_fixture("hostshell-budget", "lab", "sleep 5");
        let mut g = grant("lab", future(), json!({}));
        g["duration_sec"] = json!(1);
        let start = Instant::now();
        let err = run(&f, &g, "sleep 30", &mut || false).unwrap_err();
        assert_eq!(err, TIMEOUT);
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the budget took too long"
        );
        assert!(f.log.exists(), "the budget run never invoked SSH");
    }

    #[test]
    fn the_script_enforces_isolation_caps_and_watchdogs() {
        let caps: BTreeMap<String, u64> = [
            ("cpus", 2u64),
            ("memory_mb", 1024),
            ("disk_mb", 256),
            ("pids", 32),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_string(), value))
        .collect();
        let script = remote_script("run-1", 120, &caps, "echo 'x'; rm -rf /");
        for required in [
            // Fail closed: scratch root, nonroot, tools, a working bwrap.
            r#"[ -O "$ENTROPY_SCRATCH" ]"#,
            "id -u",
            "command -v",
            "bwrap-unavailable",
            // Isolation: a minimal root, no home, no network, no devices.
            "bwrap --unshare-all --unshare-user --disable-userns --new-session",
            "--tmpfs /",
            "--clearenv",
            "--setenv PATH /usr/bin:/bin",
            "--size 268435456 --tmpfs /",
            r#"--chdir "$BASE/work""#,
            // Caps: one transient user scope, hard limits, fsize for disk.
            "systemd-run --user --quiet --scope --collect",
            "-p MemoryMax=1024M",
            "-p CPUQuota=200%",
            "-p TasksMax=32",
            "prlimit --fsize=268435456",
            // Watchdog: heartbeat required, disconnect and budget kill the tree.
            "trap '' HUP",
            "exec 3<&0",
            "read -r _ping <&3",
            "HBGAP=60",
            "kill -s KILL",
            "systemctl --user kill",
            "heartbeat-lost",
            "time-budget-exceeded",
            // Bounded handoff: tails, base64, one line.
            "TAIL=65536",
            "base64",
            "tail -c",
        ] {
            assert!(
                script.contains(required),
                "missing {required:?} in the script"
            );
        }
        assert!(!script.contains("sudo"), "sudo leaked into the script");
        // The command text is embedded escaped through both shell layers,
        // never as raw shell.
        let command = "echo 'x'; rm -rf /";
        let script = remote_script("run-1", 120, &caps, command);
        let once = transport::shquote(command);
        let twice = once.replace('\'', "'\"'\"'");
        assert!(script.contains(&twice), "the command is not escaped twice");
        // An omitted disk cap retains the bounded scratch default.
        let no_disk: BTreeMap<String, u64> = [("cpus", 1u64)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let script = remote_script("run-2", 60, &no_disk, "true");
        assert!(script.contains("prlimit --fsize=268435456"), "{script}");
        assert!(script.contains("--size 268435456 --tmpfs /"), "{script}");
        assert!(!script.contains(" --bind "), "{script}");
        assert!(!script.contains("-p MemoryMax"), "{script}");
        // The whole script travels as one quoted argument of one shell.
        let wrapped = transport::bash_remote(&script);
        assert!(wrapped.starts_with("/bin/sh -c '"), "{wrapped}");
    }

    #[test]
    fn command_output_for_a_model_is_redacted_and_bounded() {
        let secret = "sk-test-abcdefghijklmnop1234567890";
        let f = ssh_fixture("hostshell-redact", "lab", r#"cat "$here/canned-handoff""#);
        let stdout = STANDARD.encode(format!("API_KEY={secret}\n{}", "z ".repeat(30 * 1024)));
        let stderr = STANDARD.encode(format!("token: {secret}"));
        let mut handoff = ok_handoff();
        handoff["stdout"] = json!(stdout);
        handoff["stderr"] = json!(stderr);
        std::fs::write(&f.canned, format!("{handoff}\n")).unwrap();
        let grant = grant("lab", future(), json!({}));
        let result = model_output(run(&f, &grant, "env", &mut || false).unwrap());
        assert!(!result.to_string().contains(secret), "{result}");
        assert!(result["stdout"].as_str().unwrap().len() <= 32 * 1024);
        assert_eq!(result["stdout_truncated"], json!(true));
        assert_eq!(result["stderr_truncated"], json!(false));
        assert_eq!(result["code"], json!(0));
    }

    #[test]
    fn the_remote_script_has_no_fixed_scratch_directory() {
        let script = remote_script("run-9", 60, &BTreeMap::new(), "true");
        assert!(!script.contains("/arboretum"), "{script}");
    }

    #[test]
    fn handoff_parsing_bounds_the_result() {
        // A stream past the display cap is truncated and flagged.
        let big = "z".repeat(MAX_TAIL + 1024);
        let line = json!({
            "ok": 1, "code": 0,
            "stdout": base64::engine::general_purpose::STANDARD.encode(&big),
            "stderr": "", "otail": 1, "etal": 0,
        })
        .to_string();
        let result = parse_handoff(&line, "w-test", "lab", "grant-1").unwrap();
        assert_eq!(result["stdout"].as_str().unwrap().len(), MAX_TAIL);
        assert_eq!(result["stdout_truncated"], json!(true));
        assert_eq!(result["stderr_truncated"], json!(false));
        // Undecodable or malformed content is never raw output.
        let line =
            json!({"ok": 1, "code": 0, "stdout": "!!!", "stderr": "", "otail": 0, "etal": 0})
                .to_string();
        assert_eq!(
            parse_handoff(&line, "w-test", "lab", "grant-1").unwrap_err(),
            NO_RESULT
        );
        assert_eq!(
            parse_handoff("{}", "w-test", "lab", "grant-1").unwrap_err(),
            NO_RESULT
        );
        assert_eq!(
            parse_handoff("not json", "w-test", "lab", "grant-1").unwrap_err(),
            NO_RESULT
        );
    }

    // --------------------------------------------- real-host script runs

    /// Run one generated remote script through the real local sandbox and
    /// return the single handoff line. Stdin stays open like the controller
    /// keeps it, without pings: the run must finish inside the budget. The
    /// failure-path cleanup is stripped so a run without a handoff keeps
    /// its durable state for debugging.
    fn run_remote_script(script: &str, run: &str) -> Value {
        let scratch = crate::types::scratch_root().join("host-shell-e2e");
        let base = scratch.join("host-shell").join(run).display().to_string();
        let script = format!(
            "ENTROPY_SCRATCH='{}'\n{}",
            scratch.display(),
            script.replace("rm -rf \"$BASE\" 2>/dev/null; ", "")
        );
        let mut child = Command::new("/bin/sh")
            .arg("-c")
            .arg(&script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut stdout = std::io::BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        drop(child.stdin.take());
        let status = child.wait().unwrap();
        // A refusal handoff exits non-zero by design; the JSON carries the
        // reason. Only a silent exit is a bug.
        if line.trim().is_empty() {
            for name in ["rc", "lf", "disconnected", "hb", "out", "err"] {
                let path = format!("{base}/{name}");
                if let Ok(text) = std::fs::read_to_string(&path) {
                    eprintln!("{name}: {}", text.trim());
                }
            }
            panic!("the remote script produced no handoff: {status}\n{script}");
        }
        // The handoff is in hand; the run's scratch state goes with it.
        let _ = std::fs::remove_dir_all(&base);
        serde_json::from_str(line.trim_end()).expect("one JSON handoff line")
    }

    /// The real-host sandbox is available only where bwrap exists and the
    /// user's systemd manager answers. Runners without one skip honestly.
    fn sandbox_available() -> bool {
        Path::new("/usr/bin/bwrap").is_file()
            && Command::new("systemctl")
                .args(["--user", "show-environment"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
    }

    #[test]
    fn the_remote_script_runs_the_command_isolated_on_a_real_host() {
        if !sandbox_available() {
            return;
        }
        let caps: BTreeMap<String, u64> = [("cpus", 1u64), ("memory_mb", 512), ("pids", 32)]
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect();
        let script = remote_script("e2e-ok", 60, &caps, "echo isolated-ok");
        let handoff = run_remote_script(&script, "e2e-ok");
        assert_eq!(handoff["ok"], json!(1), "{handoff}");
        assert_eq!(handoff["stdout"], json!(STANDARD.encode("isolated-ok\n")));
        assert_eq!(handoff["stderr"], json!(""));
        assert_eq!(handoff["otail"], json!(0));
        assert_eq!(handoff["etal"], json!(0));
    }

    #[test]
    fn the_remote_watchdog_enforces_the_time_budget_and_kills_the_tree() {
        if !sandbox_available() {
            return;
        }
        // A setsid descendant must die with the scope: the transient user
        // cgroup kill is the only mechanism that reaches a new session.
        let script = remote_script(
            "e2e-budget",
            3,
            &BTreeMap::new(),
            "setsid sleep 45.555 & wait",
        );
        let handoff = run_remote_script(&script, "e2e-budget");
        assert_eq!(handoff["ok"], json!(0), "{handoff}");
        assert_eq!(handoff["error"], json!("time-budget-exceeded"));
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !process_running("45.555"),
            "a setsid descendant survived the scope kill"
        );
    }

    /// True when any /proc entry carries the needle in its command line.
    fn process_running(needle: &str) -> bool {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return false;
        };
        entries.filter_map(|entry| entry.ok()).any(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            std::fs::read_to_string(entry.path().join("cmdline"))
                .is_ok_and(|cmdline| cmdline.contains(needle))
        })
    }
}
