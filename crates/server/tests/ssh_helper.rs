//! Executable-level tests for the on-demand SSH helper binary: the version
//! handshake, the protected socket, and a reconnect that keeps selected
//! roots alive across a dropped stdio pipe. No SSH and no real hosts: each
//! helper runs with an isolated XDG_RUNTIME_DIR and piped stdio.
#![cfg(unix)]

use harness::remote_helper::{Client, PROTOCOL_VERSION};
use std::io::{BufRead, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

static SERIAL: AtomicU32 = AtomicU32::new(0);

fn scratch(tag: &str) -> std::path::PathBuf {
    let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "entropy-helper-bin-{tag}-{}-{serial}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn spawn(runtime: &std::path::Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_entropy-ssh-helper"))
        .env("XDG_RUNTIME_DIR", runtime)
        .env("HOME", runtime)
        .env("SHELL", "/bin/sh")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the helper binary starts")
}

fn connect(child: &mut Child) -> Client<std::process::ChildStdout, std::process::ChildStdin> {
    let stdout = child.stdout.take().expect("piped stdout");
    let stdin = child.stdin.take().expect("piped stdin");
    let mut client = Client::new(stdout, stdin);
    client.hello().expect("the handshake succeeds");
    client
}

/// Stop a helper the test owns: it would otherwise idle for the whole
/// reconnect window before exiting.
fn stop(mut child: Child) {
    let _ = child.kill();
    let _ = child.wait();
}

/// Give the helper a moment to reach its listening state.
fn settle() {
    std::thread::sleep(Duration::from_millis(300));
}

#[test]
fn the_first_connection_rejects_an_unsupported_version() {
    let runtime = scratch("version");
    let mut child = spawn(&runtime);
    // Hand-write the first line so the reply can be inspected raw.
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    writeln!(
        stdin,
        r#"{{"id":1,"method":"hello","params":{{"version":{},"caller":"unit"}}}}"#,
        PROTOCOL_VERSION + 7
    )
    .unwrap();
    stdin.flush().unwrap();
    let mut reply = String::new();
    let mut stdout = std::io::BufReader::new(stdout);
    stdout.read_line(&mut reply).unwrap();
    assert!(
        reply.contains("unsupported_version"),
        "the reply was: {reply}"
    );
    stop(child);
    std::fs::remove_dir_all(&runtime).ok();
}

#[test]
fn a_reconnect_resumes_the_same_roots_through_the_socket() {
    let runtime = scratch("reconnect");
    let project = scratch("project");
    std::fs::write(project.join("note.txt"), "original\n").unwrap();

    // First connection: select the project root, then drop the pipe so the
    // helper sees end of file and waits on its socket.
    let mut child = spawn(&runtime);
    let mut client = connect(&mut child);
    let selection = client.select_root(project.to_str().unwrap()).unwrap();
    assert!(!selection.checkout);
    let session = client.open_terminal(&selection.root, 80, 24).unwrap();
    assert!(!session.is_empty());
    client
        .input_terminal(&session, b"export MARK=helper-ok\n")
        .unwrap();
    drop(client);
    settle();

    // The socket directory is owner-only and holds exactly one socket.
    let socket_dir = runtime.join("entropy-ssh-helper");
    let entries: Vec<_> = std::fs::read_dir(&socket_dir).unwrap().collect();
    assert_eq!(entries.len(), 1, "exactly one helper socket exists");

    // A fresh helper process proxies to the live socket: the reconnect
    // resumes the same server, so the old root handle still resolves.
    let mut reconnected = spawn(&runtime);
    let mut client = connect(&mut reconnected);
    let entries = client
        .list_files(&selection.root, "")
        .expect("the selected root survives the reconnect");
    assert!(entries.iter().any(|entry| entry.name == "note.txt"));
    client.resize_terminal(&session, 100, 30).unwrap();
    client
        .input_terminal(
            &session,
            b"printf 'entropy-%s\\n' \"$MARK\"; pwd; stty size; exit\n",
        )
        .unwrap();
    let mut output = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let poll = client.poll_terminal(&session).unwrap();
        output.extend_from_slice(&poll.output);
        if poll.exited {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the shell never exited"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let text = String::from_utf8_lossy(&output);
    assert!(text.contains("entropy-helper-ok"));
    assert!(text.contains(project.to_str().unwrap()));
    assert!(text.contains("30 100"));
    client.close_terminal(&session).unwrap();
    assert_eq!(
        client.close_terminal(&session).unwrap_err().code,
        "not_found"
    );

    // An unselected handle stays unknown.
    assert_eq!(
        client.list_files("not-a-handle", "").unwrap_err().code,
        "not_found"
    );
    drop(client);
    stop(reconnected);
    stop(child);
    std::fs::remove_dir_all(&runtime).ok();
    std::fs::remove_dir_all(&project).ok();
}

#[test]
fn each_runtime_directory_gets_its_own_socket() {
    let first = scratch("socket-a");
    let second = scratch("socket-b");
    let mut child = spawn(&first);
    let mut client = connect(&mut child);
    let selection = client.select_root("/").unwrap();
    // Close the pipe; the helper now waits on its socket.
    drop(client);
    settle();
    let mut proxy = spawn(&first);
    let mut client = connect(&mut proxy);
    assert!(client.list_files(&selection.root, "usr").is_ok());
    drop(client);
    stop(proxy);
    stop(child);
    assert!(first.join("entropy-ssh-helper").is_dir());
    assert!(!second.join("entropy-ssh-helper").exists());
    std::fs::remove_dir_all(&first).ok();
    std::fs::remove_dir_all(&second).ok();
}
