//! M6: one model-only experiment turn through the operator's live broker.
//!
//! The broker is a trusted gateway the operator manages on a local Unix
//! socket. The client connects to the socket path, verifies the peer is the
//! controller's own effective user or root, and sends one `open` request
//! line carrying the parent-built request and the model credential. Only
//! the gateway ever sees the credential: it never rides in the relay
//! child's argv, environment, files or logs.
//!
//! The gateway must answer with a bounded, timely acceptance line
//! `{accepted, request, enforcement}` that echoes the exact request and
//! whose `enforcement` matches the requested `policy`
//! (`flat_rate_no_overage` or `hard_cap`), before any model traffic. A
//! `hard_cap` acceptance means the gateway enforces the cumulative task cap
//! across all turns; the client only requires the match.
//!
//! After acceptance the same socket carries the real Codex or ACP protocol.
//! `super::bridges::turn` speaks it, but only over a child's stdio: the
//! client therefore spawns a fixed relay program (`/usr/bin/python3 -I -c`,
//! confined by the no-network `plugin_command` bwrap profile) whose stdin
//! and stdout are the bridge's pipes and whose inherited socket fd moves
//! bytes between them. The relay carries no secret and adds no framing.
//!
//! Errors follow the scoped-turn contract: anything that may have reached
//! the gateway starts with the literal `unknown:` prefix and the parent must
//! fence; every earlier failure (validation, connect, peer, pre-send
//! cancel, explicit decline) is a known-unsent static message. The
//! `seconds` budget bounds the model turn inside the bridges; the open
//! handshake gets its own slice of at most `OPEN_BUDGET`, and the
//! cancellation callback is polled at every wait of both phases.
//!
//! The relay teardown is owned by the bridges: when the turn ends the
//! bridge drops the relay's stdin, the relay shuts the socket write side
//! down and exits, and the bridges kill and reap the confined process if it
//! lingers.

use std::{
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{net::UnixStream, process::CommandExt},
    },
    path::Path,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

/// Cancellation and deadline polling interval while waiting on the broker.
const POLL: Duration = Duration::from_millis(50);
/// Longest the broker may take to answer one open request.
const OPEN_BUDGET: Duration = Duration::from_secs(10);
/// Longest one acceptance line may be before it counts as unreadable.
const REPLY_LIMIT: usize = 64 * 1024;
/// `sun_path` holds 108 bytes including the terminating NUL.
const SOCK_PATH_MAX: usize = 107;

const CANCELLED: &str = "The experiment turn was cancelled.";
const UNKNOWN_ACCEPTANCE: &str =
    "unknown: The experiment broker acceptance could not be confirmed.";

/// The fixed relay program. It copies bytes between the bridge's pipes
/// (fds 0 and 1) and the inherited broker socket fd named in argv[1],
/// never logging, framing or secret-carrying anything itself. When the
/// bridge closes its stdin the relay shuts the socket write side down; when
/// the socket ends it closes stdout and exits.
const RELAY: &str = r"
import os
import sys
import threading

FD = int(sys.argv[1])
CHUNK = 65536
SHUT_WR = 1


def pump(read_fd, write_fd):
    try:
        while True:
            data = os.read(read_fd, CHUNK)
            if not data:
                break
            os.write(write_fd, data)
    except OSError:
        pass


def from_pipes():
    pump(0, FD)
    try:
        os.shutdown(FD, SHUT_WR)
    except OSError:
        pass


def from_socket():
    pump(FD, 1)
    try:
        os.close(1)
    except OSError:
        pass


threads = [threading.Thread(target=from_pipes), threading.Thread(target=from_socket)]
for thread in threads:
    thread.start()
for thread in threads:
    thread.join()
";

/// Why a bounded wait stopped before it could finish.
enum Stall {
    Cancelled,
    Deadline,
    Io(io::Error),
}

pub(super) fn turn(
    socket: &Path,
    request: &Value,
    secret: &str,
    protocol: &str,
    model: &str,
    prompt: &str,
    seconds: u32,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<String, String> {
    if cancelled() {
        return Err(CANCELLED.into());
    }
    // Every check below runs before the broker sees anything, so each
    // message is a known-unsent static refusal.
    if !matches!(protocol, "codex" | "acp") {
        return Err(format!("Unknown experiment bridge protocol '{protocol}'."));
    }
    if model.trim().is_empty() || model.contains('\0') {
        return Err("Select an experiment model.".into());
    }
    if prompt.trim().is_empty() || prompt.contains('\0') {
        return Err("The experiment prompt is empty.".into());
    }
    if seconds == 0 {
        return Err("The experiment turn deadline must be positive.".into());
    }
    if secret.trim().is_empty() || secret.contains('\0') {
        return Err("The bridge credential is not available.".into());
    }
    if !socket.is_absolute() {
        return Err("The experiment broker socket must be an absolute path.".into());
    }
    let policy = request["policy"]
        .as_str()
        .filter(|policy| matches!(*policy, "flat_rate_no_overage" | "hard_cap"))
        .ok_or("Unknown experiment broker billing policy.")?;
    // The relay launch path is part of the turn: refuse before the open if
    // the confinement cannot start it.
    let mut command = crate::sandbox::plugin_command()?;
    let turn_deadline = Instant::now() + Duration::from_secs(u64::from(seconds));
    let deadline = turn_deadline.min(Instant::now() + OPEN_BUDGET);
    let stream = connect(socket, deadline, cancelled)?;
    peer_trusted(&stream)?;
    open(&stream, request, secret, policy, deadline, cancelled)?;
    // The relay child needs blocking fds: the handshake is over, and every
    // inherited flag except close-on-exec now belongs to the relay.
    stream
        .set_nonblocking(false)
        .map_err(|_| UNKNOWN_ACCEPTANCE)?;
    // The relay inherits the socket fd in the child only: the parent keeps
    // the close-on-exec flag, so no other process ever sees this socket.
    let relay_fd = stream.as_raw_fd();
    command
        .current_dir("/")
        .args(["--chdir", "/tmp", "--"])
        .arg("/usr/bin/python3")
        .arg("-I")
        .arg("-c")
        .arg(RELAY)
        .arg(relay_fd.to_string());
    // pre_exec runs in the forked child right before the exec, in the
    // single-threaded window where only async-signal-safe calls are allowed.
    // The closure body is lexically inside the unsafe block below.
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(relay_fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // Post-accept: the gateway already committed to the request, so every
    // remaining failure is ambiguous and fenced by the parent.
    super::bridges::turn(command, protocol, model, prompt, seconds, &mut || {
        Instant::now() >= turn_deadline || cancelled()
    })
    .map_err(|err| {
        if err == CANCELLED {
            "unknown: the bridge turn was cancelled.".to_string()
        } else {
            "unknown: no verified bridge handoff.".to_string()
        }
    })
}

/// Connect to the broker socket within the open budget, with cancellation.
fn connect(
    socket: &Path,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<UnixStream, String> {
    crate::experiments::private::with_socket_path(socket, |short| {
        Ok(connect_short(short, deadline, cancelled))
    })
    .map_err(|_| "The experiment broker could not be reached.".to_string())?
}

/// `socket` fits in a socket address.
fn connect_short(
    socket: &Path,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<UnixStream, String> {
    use std::os::unix::ffi::OsStrExt;
    let path = socket.as_os_str().as_bytes();
    if path.len() > SOCK_PATH_MAX {
        return Err("The experiment broker socket path is too long.".into());
    }
    // Set both flags atomically. Another controller thread can spawn a
    // worker between socket() and a subsequent F_SETFD.
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if raw == -1 {
        return Err("The experiment broker could not be reached.".into());
    }
    let result = unsafe {
        let mut address = libc::sockaddr_un {
            sun_family: libc::AF_UNIX as libc::sa_family_t,
            sun_path: [0; 108],
        };
        for (slot, byte) in address.sun_path.iter_mut().zip(path) {
            *slot = *byte as libc::c_char;
        }
        libc::connect(
            raw,
            std::ptr::addr_of!(address).cast::<libc::sockaddr>(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    if result == -1 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINPROGRESS) {
            unsafe { libc::close(raw) };
            return Err("The experiment broker could not be reached.".into());
        }
    }
    match wait_until_writable(raw, deadline, cancelled) {
        Ok(()) => {
            let mut code: libc::c_int = 0;
            let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
            let ok = unsafe {
                libc::getsockopt(
                    raw,
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    std::ptr::from_mut(&mut code).cast::<libc::c_void>(),
                    std::ptr::from_mut(&mut length),
                )
            };
            if ok == -1 || code != 0 {
                unsafe { libc::close(raw) };
                return Err("The experiment broker could not be reached.".into());
            }
            // The socket stays non-blocking for the handshake: every write
            // and read is poll-gated, so a stalled gateway can never block
            // the turn past its deadline.
            Ok(unsafe { UnixStream::from_raw_fd(raw) })
        }
        Err(Stall::Cancelled) => {
            unsafe { libc::close(raw) };
            Err(CANCELLED.into())
        }
        Err(Stall::Deadline) => {
            unsafe { libc::close(raw) };
            Err("The experiment broker connection timed out.".into())
        }
        Err(Stall::Io(_)) => {
            unsafe { libc::close(raw) };
            Err("The experiment broker could not be reached.".into())
        }
    }
}

/// Wait for the pending non-blocking connect to finish.
fn wait_until_writable(
    fd: libc::c_int,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), Stall> {
    loop {
        if cancelled() {
            return Err(Stall::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(Stall::Deadline);
        }
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLOUT as libc::c_short,
            revents: 0,
        };
        let ready = unsafe {
            libc::poll(
                &mut pollfd,
                1,
                POLL.min(deadline - now).as_millis() as libc::c_int,
            )
        };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(Stall::Io(error));
        }
        if ready > 0 {
            return Ok(());
        }
    }
}

/// The peer of a connected socket must be the controller's own effective
/// user or root; anything else is an untrusted broker.
fn peer_trusted(stream: &UnixStream) -> Result<(), String> {
    let mut peer = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let ok = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            std::ptr::from_mut(&mut peer).cast::<libc::c_void>(),
            std::ptr::from_mut(&mut length),
        )
    };
    if ok == -1 || (peer.uid != unsafe { libc::geteuid() } && peer.uid != 0) {
        return Err("The experiment broker socket peer is not trusted.".into());
    }
    Ok(())
}

/// Send the open line and require the matching acceptance before any model
/// traffic. Every failure after the first written byte is ambiguous.
fn open(
    stream: &UnixStream,
    request: &Value,
    secret: &str,
    policy: &str,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), String> {
    let fd = stream.as_raw_fd();
    let mut line = json!({"op": "open", "request": request, "credential": secret}).to_string();
    line.push('\n');
    let mut sent = 0usize;
    if let Err(stall) = write_all(fd, line.as_bytes(), &mut sent, deadline, cancelled) {
        return Err(if sent > 0 {
            UNKNOWN_ACCEPTANCE.into()
        } else if matches!(stall, Stall::Cancelled) {
            CANCELLED.into()
        } else {
            "The experiment broker open request could not be delivered.".into()
        });
    }
    // Post-send: the gateway may already act on the line, so every failure
    // of the acceptance read is fenced, including cancellation.
    let reply = read_line(fd, deadline, cancelled).map_err(|_| UNKNOWN_ACCEPTANCE)?;
    let reply: Value = serde_json::from_slice(&reply).map_err(|_| UNKNOWN_ACCEPTANCE)?;
    match reply.get("accepted") {
        Some(Value::Bool(true)) => {}
        Some(Value::Bool(false)) => {
            // An explicit decline is a definite rejection: known unsent.
            return Err("The experiment broker declined the turn.".into());
        }
        _ => return Err(UNKNOWN_ACCEPTANCE.into()),
    }
    if reply.get("request") != Some(request) {
        return Err(UNKNOWN_ACCEPTANCE.into());
    }
    if reply.get("enforcement").and_then(Value::as_str) != Some(policy) {
        return Err(UNKNOWN_ACCEPTANCE.into());
    }
    Ok(())
}

/// Write every byte within the deadline, tracking how much went out.
fn write_all(
    fd: libc::c_int,
    mut data: &[u8],
    sent: &mut usize,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), Stall> {
    while !data.is_empty() {
        if cancelled() {
            return Err(Stall::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(Stall::Deadline);
        }
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLOUT as libc::c_short,
            revents: 0,
        };
        let ready = unsafe {
            libc::poll(
                &mut pollfd,
                1,
                POLL.min(deadline - now).as_millis() as libc::c_int,
            )
        };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(Stall::Io(error));
        }
        if ready == 0 {
            continue;
        }
        let written = unsafe { libc::write(fd, data.as_ptr().cast::<libc::c_void>(), data.len()) };
        if written > 0 {
            data = &data[written as usize..];
            *sent += written as usize;
            continue;
        }
        if written == 0 {
            continue;
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => continue,
            _ => return Err(Stall::Io(error)),
        }
    }
    Ok(())
}

/// Read one newline-terminated line within the deadline and reply limit.
fn read_line(
    fd: libc::c_int,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<Vec<u8>, Stall> {
    let mut line = Vec::new();
    loop {
        if cancelled() {
            return Err(Stall::Cancelled);
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(Stall::Deadline);
        }
        if line.len() >= REPLY_LIMIT {
            return Err(Stall::Io(io::Error::new(
                io::ErrorKind::InvalidData,
                "the broker acceptance line is too long",
            )));
        }
        let mut pollfd = libc::pollfd {
            fd,
            events: libc::POLLIN as libc::c_short,
            revents: 0,
        };
        let ready = unsafe {
            libc::poll(
                &mut pollfd,
                1,
                POLL.min(deadline - now).as_millis() as libc::c_int,
            )
        };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(Stall::Io(error));
        }
        if ready == 0 {
            continue;
        }
        let mut buffer = [0u8; 8192];
        let read =
            unsafe { libc::read(fd, buffer.as_mut_ptr().cast::<libc::c_void>(), buffer.len()) };
        if read > 0 {
            line.extend_from_slice(&buffer[..read as usize]);
            if let Some(end) = line.iter().position(|byte| *byte == b'\n') {
                line.truncate(end);
                return Ok(line);
            }
            continue;
        }
        if read == 0 {
            return Err(Stall::Io(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the broker closed the connection",
            )));
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => continue,
            _ => return Err(Stall::Io(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::connect;
    use super::turn;

    #[test]
    fn the_gateway_socket_of_a_long_state_directory_is_reachable() {
        let dir = crate::types::scratch_root()
            .join(format!("gateway-{}", uuid::Uuid::new_v4()))
            .join("d".repeat(120));
        std::fs::create_dir_all(&dir).unwrap();
        // The gateway binds through a handle of the directory.
        let handle = std::fs::File::open(&dir).unwrap();
        let short = format!(
            "/proc/self/fd/{}/bridge.sock",
            std::os::fd::AsRawFd::as_raw_fd(&handle)
        );
        let _gateway = std::os::unix::net::UnixListener::bind(short).unwrap();
        let deadline = Instant::now() + TEST_WAIT;
        connect(&dir.join("bridge.sock"), deadline, &mut || false).unwrap();
    }
    use serde_json::{json, Value};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    /// The limit of a wait for something that must come.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    const MODEL: &str = "fixture-model";
    const PROMPT: &str = "Answer with the fixture text.";
    const ANSWER: &str = "Fixture answer. Second part.";
    const SECRET: &str = "fixture-secret-sentinel-value";

    /// The synthetic broker: a private Unix listener that answers the open
    /// line, then speaks the real protocol on the same connection. It proves
    /// the wire shape by asserting the open line it received, and it exits
    /// as soon as the client hangs up.
    const GATEWAY: &str = r#"
import json
import os
import select
import socket
import sys
import time

PATH = sys.argv[1]
MODE = sys.argv[2]
MODEL = os.environ.get("BROKER_FIXTURE_MODEL", "fixture-model")
PROMPT = os.environ.get("BROKER_FIXTURE_PROMPT", "fixture prompt")
OUT = os.environ.get("BROKER_FIXTURE_DIR", ".")


def mark(name, content="1"):
    with open(os.path.join(OUT, name), "w") as handle:
        handle.write(content)


def send(message):
    # The ACP SDK requires the "jsonrpc": "2.0" member on every message;
    # the codex side ignores the extra member.
    sys.stdout.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
    sys.stdout.flush()


def receive():
    line = sys.stdin.readline()
    if not line:
        sys.exit(0)
    return json.loads(line)


def wait_for_client():
    for _ in sys.stdin:
        pass


listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
listener.bind(PATH)
listener.listen(1)
mark("listening")
conn, _ = listener.accept()
mark("connected")
listener.close()
os.dup2(conn.fileno(), 0)
os.dup2(conn.fileno(), 1)


def broker_open():
    message = receive()
    assert message.get("op") == "open", message
    request = message.get("request")
    assert isinstance(request, dict), message
    credential = message.get("credential")
    assert isinstance(credential, str) and credential, message
    mark("open-line", json.dumps(message))
    if MODE == "decline":
        send({"accepted": False})
        return False
    if MODE == "bad-echo":
        wrong = dict(request)
        wrong["model"] = "some-other-model"
        send({"accepted": True, "request": wrong, "enforcement": request["policy"]})
        return False
    if MODE == "bad-cap":
        other = "flat_rate_no_overage" if request["policy"] == "hard_cap" else "hard_cap"
        send({"accepted": True, "request": request, "enforcement": other})
        return False
    if MODE == "malformed":
        sys.stdout.write("not-json\n")
        sys.stdout.flush()
        return False
    if MODE == "eof":
        conn.close()
        os.close(0)
        os.close(1)
        sys.exit(0)
    if MODE == "silent":
        return False
    send({"accepted": True, "request": request, "enforcement": request["policy"]})
    return True


def wait_gone():
    while sys.stdin.readline():
        pass


if not broker_open():
    wait_gone()
    sys.exit(0)

MODEL_OPTION = {
    "id": "model",
    "name": "Model",
    "category": "model",
    "type": "select",
    "currentValue": "default-model",
    "options": [
        {"value": "default-model", "name": "Default model"},
        {"value": MODEL, "name": "Requested model"},
    ],
}


def codex_handshake():
    message = receive()
    assert message.get("method") == "initialize", message
    assert message.get("params", {}).get("clientInfo", {}).get("name"), message
    send({"id": message["id"], "result": {
        "userAgent": "codex-app-server-fixture",
        "codexHome": "/codex-home",
        "platformFamily": "unix",
        "platformOs": "linux",
    }})
    message = receive()
    assert message.get("method") == "initialized", message


def codex_models():
    message = receive()
    assert message.get("method") == "model/list", message
    send({"id": message["id"], "result": {
        "data": [{"id": "wanted", "model": MODEL}],
        "nextCursor": None,
    }})


def codex_thread():
    message = receive()
    assert message.get("method") == "thread/start", message
    params = message.get("params", {})
    assert params.get("model") == MODEL, params
    assert params.get("approvalPolicy") == "never", params
    assert params.get("ephemeral") is True, params
    send({"id": message["id"], "result": {"thread": {"id": "thr_1"}, "model": MODEL}})


def codex_turn():
    message = receive()
    assert message.get("method") == "turn/start", message
    params = message.get("params", {})
    assert params.get("threadId") == "thr_1", params
    assert params.get("input") == [{"type": "text", "text": PROMPT}], params
    assert params.get("sandboxPolicy") == {
        "type": "externalSandbox",
        "networkAccess": "enabled",
    }, params
    send({"id": message["id"], "result": {"turn": {"id": "turn_1", "status": "inProgress"}}})


def codex_answer():
    send({"method": "item/started", "params": {"threadId": "thr_1", "turnId": "turn_1",
          "item": {"id": "msg_1", "type": "agentMessage"}}})
    send({"method": "item/completed", "params": {"threadId": "thr_1", "turnId": "turn_1",
          "item": {"id": "msg_1", "type": "agentMessage", "text": "Fixture answer. "}}})
    send({"method": "item/completed", "params": {"threadId": "thr_1", "turnId": "turn_1",
          "item": {"id": "msg_2", "type": "agentMessage", "text": "Second part."}}})
    send({"method": "turn/completed", "params": {"threadId": "thr_1",
          "turn": {"id": "turn_1", "status": "completed"}}})


def codex_interrupt_ack(limit=10.0):
    end = time.monotonic() + limit
    while True:
        remaining = end - time.monotonic()
        if remaining <= 0:
            return False
        ready, _, _ = select.select([sys.stdin], [], [], remaining)
        if not ready:
            return False
        line = sys.stdin.readline()
        if not line:
            return False
        message = json.loads(line)
        if message.get("method") == "turn/interrupt":
            mark("interrupted")
            send({"method": "turn/completed", "params": {"threadId": "thr_1",
                  "turn": {"id": "turn_1", "status": "interrupted"}}})
            return True


def acp_initialize():
    message = receive()
    assert message.get("method") == "initialize", message
    params = message.get("params", {})
    assert params.get("clientInfo", {}).get("name"), message
    send({"id": message["id"], "result": {
        "protocolVersion": 1,
        "agentCapabilities": {"loadSession": False},
        "agentInfo": {"name": "fixture-agent", "version": "1.0"},
        "authMethods": [],
    }})


def acp_session():
    message = receive()
    assert message.get("method") == "session/new", message
    assert os.path.isabs(message.get("params", {}).get("cwd", "")), message
    send({"id": message["id"],
          "result": {"sessionId": "sess_1", "configOptions": [MODEL_OPTION]}})


def acp_select():
    message = receive()
    assert message.get("method") == "session/set_config_option", message
    params = message.get("params", {})
    assert params.get("configId") == "model", params
    assert params.get("value") == MODEL, params
    confirmed = json.loads(json.dumps(MODEL_OPTION))
    confirmed["currentValue"] = MODEL
    send({"id": message["id"], "result": {"configOptions": [confirmed]}})


def acp_prompt():
    message = receive()
    assert message.get("method") == "session/prompt", message
    params = message.get("params", {})
    assert params.get("sessionId") == "sess_1", params
    prompt = params.get("prompt", [])
    assert len(prompt) == 1 and prompt[0].get("type") == "text", params
    assert prompt[0].get("text") == PROMPT, params
    return message["id"]


if MODE.startswith("codex"):
    codex_handshake()
    codex_models()
    codex_thread()
    codex_turn()
    if MODE == "codex-ok":
        codex_answer()
    elif MODE == "codex-cancel":
        mark("turn-started")
        if not codex_interrupt_ack():
            sys.exit(4)
    wait_for_client()
    sys.exit(0)

if MODE.startswith("acp"):
    acp_initialize()
    acp_session()
    acp_select()
    prompt_id = acp_prompt()
    if MODE == "acp-ok":
        mark("turn-started")
        for chunk in ("Fixture answer. ", "Second part."):
            send({"method": "session/update", "params": {"sessionId": "sess_1",
                  "update": {"sessionUpdate": "agent_message_chunk",
                             "content": {"type": "text", "text": chunk}}}})
        send({"id": prompt_id, "result": {"stopReason": "end_turn"}})
    wait_for_client()
    sys.exit(0)
"#;

    fn fixture(name: &str) -> PathBuf {
        let dir = crate::types::scratch_root()
            .join("experiments-broker")
            .join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        std::fs::write(dir.join("gateway.py"), GATEWAY).expect("write fixture script");
        dir
    }

    /// Spawn the synthetic broker and wait until it listens.
    fn spawn_gateway(name: &str, mode: &str) -> (PathBuf, PathBuf, std::process::Child) {
        let dir = fixture(name);
        let socket = dir.join("broker.sock");
        let child = Command::new("/usr/bin/python3")
            .arg(dir.join("gateway.py"))
            .arg(&socket)
            .arg(mode)
            .env("BROKER_FIXTURE_MODEL", MODEL)
            .env("BROKER_FIXTURE_PROMPT", PROMPT)
            .env("BROKER_FIXTURE_DIR", &dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn the broker fixture");
        let start = Instant::now();
        while start.elapsed() < TEST_WAIT {
            if dir.join("listening").exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            dir.join("listening").exists(),
            "the broker fixture never started listening"
        );
        (dir, socket, child)
    }

    fn broker_request(policy: &str, protocol: &str) -> Value {
        json!({
            "project": "experiment-project",
            "task": "task-one",
            "turn": 1,
            "provider": "fixture-provider",
            "protocol": protocol,
            "model": MODEL,
            "scope": "personal",
            "account": "account-one",
            "policy": policy,
            "limit_micros": 1_000_000,
            "deadline": 4102444800000i64,
            "nonce": "nonce-one",
        })
    }

    fn marker(dir: &Path, name: &str) -> Option<String> {
        std::fs::read_to_string(dir.join(name)).ok()
    }

    #[test]
    fn codex_roundtrip_returns_only_the_final_text() {
        let (dir, socket, mut child) = spawn_gateway("codex-roundtrip", "codex-ok");
        let request = broker_request("flat_rate_no_overage", "codex");
        let result = turn(
            &socket,
            &request,
            SECRET,
            "codex",
            MODEL,
            PROMPT,
            30,
            &mut || false,
        );
        assert_eq!(result.expect("a completed turn"), ANSWER);
        let status = child.wait().expect("wait for the broker fixture");
        assert!(status.success(), "the broker fixture failed: {status}");
        // The gateway saw exactly one well-formed open line carrying the
        // exact request and the credential.
        let open_line: Value = serde_json::from_str(&marker(&dir, "open-line").expect("open line"))
            .expect("the open line is valid JSON");
        assert_eq!(open_line["op"], "open");
        assert_eq!(open_line["request"], request);
        assert_eq!(open_line["credential"], SECRET);
    }

    #[test]
    fn acp_roundtrip_under_a_hard_cap_returns_only_the_final_text() {
        let (dir, socket, mut child) = spawn_gateway("acp-roundtrip", "acp-ok");
        let request = broker_request("hard_cap", "acp");
        let result = turn(
            &socket,
            &request,
            SECRET,
            "acp",
            MODEL,
            PROMPT,
            30,
            &mut || false,
        );
        assert_eq!(result.expect("a completed turn"), ANSWER);
        let status = child.wait().expect("wait for the broker fixture");
        assert!(status.success(), "the broker fixture failed: {status}");
        let open_line: Value = serde_json::from_str(&marker(&dir, "open-line").expect("open line"))
            .expect("the open line is valid JSON");
        assert_eq!(open_line["request"]["policy"], "hard_cap");
    }

    #[test]
    fn a_declined_open_is_a_known_unsent_static_message() {
        let (dir, socket, mut child) = spawn_gateway("broker-declined", "decline");
        let request = broker_request("flat_rate_no_overage", "codex");
        let error = turn(
            &socket,
            &request,
            SECRET,
            "codex",
            MODEL,
            PROMPT,
            30,
            &mut || false,
        )
        .expect_err("a declined open must fail the turn");
        assert_eq!(error, "The experiment broker declined the turn.");
        assert!(!error.starts_with("unknown:"));
        let status = child.wait().expect("wait for the broker fixture");
        assert!(status.success(), "the broker fixture failed: {status}");
    }

    #[test]
    fn a_mismatched_request_echo_is_ambiguous() {
        let (_dir, socket, mut child) = spawn_gateway("broker-bad-echo", "bad-echo");
        let request = broker_request("flat_rate_no_overage", "codex");
        let error = turn(
            &socket,
            &request,
            SECRET,
            "codex",
            MODEL,
            PROMPT,
            30,
            &mut || false,
        )
        .expect_err("an echo that does not bind the request must fail");
        assert!(error.starts_with("unknown:"), "{error}");
        let _ = child.wait();
    }

    #[test]
    fn a_mismatched_enforcement_is_ambiguous() {
        let (_dir, socket, mut child) = spawn_gateway("broker-bad-cap", "bad-cap");
        let request = broker_request("hard_cap", "codex");
        let error = turn(
            &socket,
            &request,
            SECRET,
            "codex",
            MODEL,
            PROMPT,
            30,
            &mut || false,
        )
        .expect_err("an enforcement that does not bind the policy must fail");
        assert!(error.starts_with("unknown:"), "{error}");
        let _ = child.wait();
    }

    #[test]
    fn a_silent_broker_times_out_ambiguously_and_bounded() {
        let (_dir, socket, mut child) = spawn_gateway("broker-silent", "silent");
        let request = broker_request("flat_rate_no_overage", "codex");
        let started = Instant::now();
        let error = turn(
            &socket,
            &request,
            SECRET,
            "codex",
            MODEL,
            PROMPT,
            1,
            &mut || false,
        )
        .expect_err("a silent broker must time out");
        assert!(error.starts_with("unknown:"), "{error}");
        assert!(
            started.elapsed() < Duration::from_secs(8),
            "the open was not bounded"
        );
        let _ = child.wait();
    }

    #[test]
    fn a_malformed_or_closed_acceptance_is_ambiguous() {
        for (name, mode) in [("broker-malformed", "malformed"), ("broker-eof", "eof")] {
            let (_dir, socket, mut child) = spawn_gateway(name, mode);
            let request = broker_request("flat_rate_no_overage", "codex");
            let error = turn(
                &socket,
                &request,
                SECRET,
                "codex",
                MODEL,
                PROMPT,
                30,
                &mut || false,
            )
            .expect_err("a broken acceptance must fail the turn");
            assert!(error.starts_with("unknown:"), "{error}");
            let _ = child.wait();
        }
    }

    #[test]
    fn a_cancelled_open_after_send_is_ambiguous() {
        let (_dir, socket, mut child) = spawn_gateway("broker-cancel-open", "silent");
        let request = broker_request("flat_rate_no_overage", "codex");
        let started = Instant::now();
        // Cancel shortly after the open line went out: the outcome is no
        // longer knowable, so it must be fenced.
        let error = turn(
            &socket,
            &request,
            SECRET,
            "codex",
            MODEL,
            PROMPT,
            30,
            &mut || started.elapsed() > Duration::from_millis(300),
        )
        .expect_err("a cancelled open must fail the turn");
        assert!(error.starts_with("unknown:"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(10));
        let _ = child.wait();
    }

    #[test]
    fn a_cancel_after_acceptance_interrupts_and_is_ambiguous() {
        let (dir, socket, mut child) = spawn_gateway("broker-cancel-turn", "codex-cancel");
        let request = broker_request("flat_rate_no_overage", "codex");
        // Cancel only after the gateway confirms the turn started.
        let error = turn(
            &socket,
            &request,
            SECRET,
            "codex",
            MODEL,
            PROMPT,
            30,
            &mut || dir.join("turn-started").exists(),
        )
        .expect_err("a cancelled turn must fail");
        assert!(error.starts_with("unknown:"), "{error}");
        assert!(error.contains("cancelled"), "{error}");
        let deadline = Instant::now() + TEST_WAIT;
        while Instant::now() < deadline && marker(&dir, "interrupted").is_none() {
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(
            marker(&dir, "interrupted").is_some(),
            "the bridge must interrupt the turn it cancels"
        );
        let _ = child.wait();
    }

    #[test]
    fn a_pre_cancelled_turn_never_touches_the_socket() {
        // No listener exists at all: the refusal must come from the
        // cancellation check, not from a connection attempt.
        let error = turn(
            Path::new("/arboretum/does-not-exist.sock"),
            &broker_request("flat_rate_no_overage", "codex"),
            SECRET,
            "codex",
            MODEL,
            PROMPT,
            30,
            &mut || true,
        )
        .expect_err("a pre-cancelled turn must fail");
        assert_eq!(error, "The experiment turn was cancelled.");
    }

    #[test]
    fn invalid_turns_are_refused_before_any_send() {
        // A relative socket path, a foreign protocol, empty model and prompt,
        // a zero deadline, a missing credential and a foreign billing policy
        // are all refused before the broker sees anything.
        let socket = Path::new("relative.sock");
        let request = broker_request("flat_rate_no_overage", "codex");
        let cases: Vec<(&str, Result<String, String>)> = vec![
            (
                "relative socket",
                turn(
                    socket,
                    &request,
                    SECRET,
                    "codex",
                    MODEL,
                    PROMPT,
                    30,
                    &mut || false,
                ),
            ),
            (
                "foreign protocol",
                turn(
                    Path::new("/arboretum/does-not-exist.sock"),
                    &request,
                    SECRET,
                    "nope",
                    MODEL,
                    PROMPT,
                    30,
                    &mut || false,
                ),
            ),
            (
                "empty model",
                turn(
                    Path::new("/arboretum/does-not-exist.sock"),
                    &request,
                    SECRET,
                    "codex",
                    " ",
                    PROMPT,
                    30,
                    &mut || false,
                ),
            ),
            (
                "empty prompt",
                turn(
                    Path::new("/arboretum/does-not-exist.sock"),
                    &request,
                    SECRET,
                    "codex",
                    MODEL,
                    "",
                    30,
                    &mut || false,
                ),
            ),
            (
                "zero deadline",
                turn(
                    Path::new("/arboretum/does-not-exist.sock"),
                    &request,
                    SECRET,
                    "codex",
                    MODEL,
                    PROMPT,
                    0,
                    &mut || false,
                ),
            ),
            (
                "missing credential",
                turn(
                    Path::new("/arboretum/does-not-exist.sock"),
                    &request,
                    " ",
                    "codex",
                    MODEL,
                    PROMPT,
                    30,
                    &mut || false,
                ),
            ),
            (
                "foreign policy",
                turn(
                    Path::new("/arboretum/does-not-exist.sock"),
                    &json!({"policy": "metered"}),
                    SECRET,
                    "codex",
                    MODEL,
                    PROMPT,
                    30,
                    &mut || false,
                ),
            ),
        ];
        for (name, result) in cases {
            let error = result.expect_err(name);
            assert!(!error.starts_with("unknown:"), "{name}: {error}");
            assert!(!error.is_empty(), "{name}");
        }
    }

    #[test]
    fn an_unreachable_socket_is_known_unsent() {
        let error = turn(
            Path::new("/arboretum/does-not-exist.sock"),
            &broker_request("flat_rate_no_overage", "codex"),
            SECRET,
            "codex",
            MODEL,
            PROMPT,
            5,
            &mut || false,
        )
        .expect_err("a missing socket must fail the turn");
        assert_eq!(error, "The experiment broker could not be reached.");
        assert!(!error.starts_with("unknown:"));
    }
}
