//! Count storage barriers on cold chat's first-delta path, not scheduler time.
#![cfg(target_os = "linux")]

use harness::chat_model::ChatEvent;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use std::io::Write;

/// The limit of a wait for something that must come.
const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

#[path = "support/syncs.rs"]
#[allow(dead_code)]
mod syncs;

#[test]
fn cold_chat_syncs_the_intent_but_not_terminal_metadata_before_its_first_delta() {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let state = Controller::scratch("m88-barriers");
    let controller = Controller::open_fixture(&state, 1).unwrap();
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
    syncs::watch(&state);
    std::thread::scope(|scope| {
        let (release, first_delta) = std::sync::mpsc::channel();
        let state = &state;
        let provider = scope.spawn(move || {
            let mut request = server
                .recv_timeout(TEST_WAIT)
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
                .recv_timeout(TEST_WAIT)
                .expect("first delta was not forwarded");
            writer.write_all(b"e\r\ndata: [DONE]\n\n\r\n0\r\n\r\n").unwrap();
            writer.flush().unwrap();
        });
        let mut barriers = None;
        let response = controller
            .chat_streaming(&project.id, None, "hi", None, None, &mut |event| {
                if matches!(event, ChatEvent::Delta(_)) {
                    barriers.get_or_insert_with(|| {
                        let recorded = syncs::counts();
                        release.send(()).unwrap();
                        recorded
                    });
                }
            })
            .unwrap();
        provider.join().unwrap();
        assert_eq!(response.text, "first");
        let syncs::Counts {
            terminals,
            traces,
            usage,
            ..
        } = barriers.expect("missing first delta");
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
