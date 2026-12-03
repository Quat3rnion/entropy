//! Count storage barriers on cold chat's first-delta path, not scheduler time.
#![cfg(target_os = "linux")]

use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::OnceLock;

static STATE: OnceLock<PathBuf> = OnceLock::new();
static TERMINALS: AtomicUsize = AtomicUsize::new(0);
static TRACES: AtomicUsize = AtomicUsize::new(0);
static USAGE: AtomicUsize = AtomicUsize::new(0);

fn sync(fd: libc::c_int, syscall: libc::c_long) -> libc::c_int {
    if let Some(state) = STATE.get() {
        if let Ok(path) = std::fs::read_link(format!("/proc/self/fd/{fd}")) {
            if let Ok(file) = path.strip_prefix(state) {
                let counter = match file.to_str() {
                    Some("terminals.db" | "terminals.db-journal" | "terminals.db-wal") => {
                        Some(&TERMINALS)
                    }
                    Some("traces.db" | "traces.db-journal" | "traces.db-wal") => Some(&TRACES),
                    Some("usage.db" | "usage.db-journal" | "usage.db-wal") => Some(&USAGE),
                    _ => None,
                };
                if let Some(counter) = counter {
                    counter.fetch_add(1, Relaxed);
                }
            }
        }
    }
    // Forward the ABI call to Linux without going through the interposed symbol.
    unsafe { libc::syscall(syscall, fd) as libc::c_int }
}

// These symbols apply only to this test executable, including bundled SQLite.
#[unsafe(no_mangle)]
extern "C" fn fsync(fd: libc::c_int) -> libc::c_int {
    sync(fd, libc::SYS_fsync)
}

#[unsafe(no_mangle)]
extern "C" fn fdatasync(fd: libc::c_int) -> libc::c_int {
    sync(fd, libc::SYS_fdatasync)
}

#[test]
fn cold_chat_syncs_the_intent_but_not_terminal_metadata_before_its_first_delta() {
    assert!(
        std::path::Path::new("/proc/self/fd").is_dir(),
        "the sync counter requires Linux procfs at /proc"
    );
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let state = Controller::scratch("m88-barriers");
    std::fs::create_dir(&state).unwrap();
    // Keep the mock test offline, including the background pricing refresh.
    std::fs::write(state.join("models-dev.json"), r#"{"mock":{"models":{}}}"#).unwrap();
    let controller = Controller::open(&state, 1).unwrap();
    let project = controller.board.create_project("demo").unwrap();
    controller
        .providers
        .create_with_protocol(
            "mock",
            ProviderKind::Local,
            "model-x",
            Some(&base),
            AuthSource::None,
            ProviderProtocol::OpenAI,
        )
        .unwrap();
    STATE.set(state.canonicalize().unwrap()).unwrap();
    std::thread::scope(|scope| {
        let (release, first_delta) = std::sync::mpsc::channel();
        let state = &state;
        let provider = scope.spawn(move || {
            let mut request = server
                .recv_timeout(std::time::Duration::from_secs(15))
                .unwrap()
                .expect("no provider request");
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            assert!(body.contains("no saved changes"), "{body}");
            let reader = rusqlite::Connection::open_with_flags(
                state.join("usage.db"),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let intents: i64 = reader
                .query_row("SELECT COUNT(*) FROM usage_records WHERE errors=1", [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(intents, 1, "intent was not committed before dispatch");
            let mut writer = request.into_writer();
            writer.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n").unwrap();
            let chunk = "data: {\"choices\":[{\"delta\":{\"content\":\"first\"}}]}\n\n";
            write!(writer, "{:x}\r\n{chunk}\r\n", chunk.len()).unwrap();
            writer.flush().unwrap();
            first_delta
                .recv_timeout(std::time::Duration::from_secs(15))
                .expect("first delta was not forwarded");
            writer.write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n").unwrap();
            writer.flush().unwrap();
        });
        let mut barriers = None;
        let response = controller
            .chat_streaming(&project.id, None, "hi", None, None, &mut |event| {
                if matches!(event, ChatEvent::Delta(_)) {
                    barriers.get_or_insert_with(|| {
                        let recorded = (
                            TERMINALS.load(Relaxed),
                            TRACES.load(Relaxed),
                            USAGE.load(Relaxed),
                        );
                        release.send(()).unwrap();
                        recorded
                    });
                }
            })
            .unwrap();
        provider.join().unwrap();
        assert_eq!(response.text, "first");
        let (terminals, traces, usage) = barriers.expect("missing first delta");
        eprintln!("Pre-delta syncs: terminals={terminals}, traces={traces}, usage={usage}");
        // No terminal mutation, one trace session insert, and one durable
        // intent insert. The provider is still waiting when we count them.
        assert!(
            traces > 0 || usage > 0,
            "the sync counter saw no SQLite sync calls; verify interception or durability settings"
        );
        assert_eq!(terminals, 0, "reading the terminal brief must not write");
        assert_eq!(traces, 1, "a cold chat starts one trace session");
        assert_eq!(usage, 1, "intent needs one durable sync, before dispatch");
    });
    drop(controller);
    std::fs::remove_dir_all(state).unwrap();
}
