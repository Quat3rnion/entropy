//! Forge text that waits for a model: upgrade, ended sessions, the next run
//! of a card, and lookups that get no answer.

use chrono::{DateTime, TimeDelta, Utc};
use harness::{
    agent::{
        AgentError, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage, ModelResponse,
        ScriptedModel, ToolCall,
    },
    board::CardStatus,
    card_run::{run_card, CardRunPolicy},
    controller::Controller,
    fixture::DisposableRepo,
    forge::ForgeError,
    forge_feed::{EventKind, FeedForge, Item, Observation, RemoteEvent},
    forge_store::{link_payload, ForgeLinkKind},
    server::Api,
    sessions::{InjectionKind, InjectionState, SessionStatus},
};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Default)]
enum Answer {
    #[default]
    Writer,
    Stranger,
    Down,
    Limited,
}

#[derive(Default)]
struct State {
    events: Vec<RemoteEvent>,
    answer: Answer,
    asked: Vec<String>,
}

#[derive(Default)]
struct Mock(Mutex<State>);

impl FeedForge for Mock {
    fn poll(&self, _: &Item, _: DateTime<Utc>) -> Result<Observation, ForgeError> {
        Ok(Observation {
            identity: "entropy-publisher".into(),
            events: self.0.lock().unwrap().events.clone(),
            state: None,
            incomplete: false,
        })
    }

    fn people(&self, _: &Item) -> Result<Vec<String>, ForgeError> {
        Ok(vec![])
    }

    fn validate_user(&self, _: &Item, name: &str) -> Result<String, ForgeError> {
        Ok(name.into())
    }

    fn write_access(&self, _: &Item, subject: &str) -> Result<Option<bool>, ForgeError> {
        let mut state = self.0.lock().unwrap();
        state.asked.push(subject.into());
        match state.answer {
            Answer::Writer => Ok(Some(true)),
            Answer::Stranger => Ok(Some(false)),
            Answer::Down => Err(ForgeError::Read("unavailable".into())),
            Answer::Limited => Err(ForgeError::RateLimited(Duration::from_secs(3_600))),
        }
    }
}

struct Fixture {
    dir: PathBuf,
    api: Option<Api>,
    project: String,
    mock: Arc<Mock>,
    _repo: DisposableRepo,
}

struct Recorder(ScriptedModel, Arc<Mutex<Vec<String>>>);

impl ModelAdapter for Recorder {
    fn route(&self) -> InferenceRoute {
        InferenceRoute::Scripted
    }

    fn infer(&self, messages: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
        let text = messages.iter().find_map(|part| match part {
            ModelMessage::User(text) => Some(text.clone()),
            _ => None,
        });
        self.1.lock().unwrap().push(text.unwrap_or_default());
        self.0.infer(messages)
    }
}

fn open(dir: &std::path::Path, mock: Arc<Mock>) -> Api {
    Api::new(Arc::new(
        Controller::open_fixture(dir, 4)
            .unwrap()
            .with_feed_forge(mock),
    ))
}

impl Fixture {
    fn new() -> Self {
        let dir = Controller::scratch("forge-handover");
        let mock = Arc::new(Mock::default());
        let api = open(&dir, mock.clone());
        let repo = DisposableRepo::new("handover");
        repo.write(
            "Cargo.toml",
            "[package]\nname = \"handover\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        );
        repo.write("src/lib.rs", "pub fn calc() -> i32 { 7 }\n");
        repo.git_ok(&["add", "."]);
        repo.git_ok(&["commit", "-qm", "baseline"]);
        repo.git_ok(&[
            "remote",
            "add",
            "origin",
            "https://github.com/example/project.git",
        ]);
        let board = &api.controller.board;
        let project = board.create_project("handover").unwrap().id;
        harness::git_projects::locate(board, &project, repo.root.to_str().unwrap()).unwrap();
        Self {
            dir,
            api: Some(api),
            project,
            mock,
            _repo: repo,
        }
    }

    fn api(&self) -> &Api {
        self.api.as_ref().unwrap()
    }

    fn c(&self) -> &Arc<Controller> {
        &self.api().controller
    }

    fn card(&self, number: u64) -> String {
        let card = self
            .c()
            .board
            .create_card(&self.project, "Change", "Use checked math.", 1, &[])
            .unwrap()
            .id;
        self.c()
            .forge
            .link(&link_payload(
                &card,
                &self.project,
                ForgeLinkKind::MergeRequest,
                "github.com/example/project",
                &json!({"iid":number,"title":"Change","state":"opened",
                    "web_url":format!("https://github.com/example/project/pull/{number}")}),
            ))
            .unwrap();
        card
    }

    /// A card that finished, so that only forge feedback makes it Ready.
    fn done_card(&self, number: u64) -> String {
        let card = self.card(number);
        let board = &self.c().board;
        board.ready(&card).unwrap();
        board.mark_running(&card).unwrap();
        board.request_review(&card).unwrap();
        board.mark_done(&card).unwrap();
        card
    }

    fn running_card(&self, number: u64) -> (String, String) {
        let card = self.card(number);
        let c = self.c();
        c.board.ready(&card).unwrap();
        c.board.mark_running(&card).unwrap();
        let session = c.sessions.create("agent", &self.project, "goal").unwrap();
        c.sessions.link_card(&card, &session.id).unwrap();
        (card, session.id)
    }

    fn push(&self, id: &str, kind: EventKind, url: &str) {
        let write = !matches!(kind, EventKind::CheckFailed);
        self.mock.0.lock().unwrap().events.push(RemoteEvent {
            id: id.into(),
            kind,
            author: Some("helper".into()),
            bot: false,
            write_access: write.then_some(true),
            access_pending: None,
            url: url.into(),
            text: format!("Feedback {id}"),
            at: Utc::now() + TimeDelta::seconds(1),
        });
    }

    fn feedback(&self, kind: EventKind) {
        self.push("r1", kind, "https://github.com/example/project/pull/1#r1");
    }

    fn answer(&self, answer: Answer) {
        self.mock.0.lock().unwrap().answer = answer;
    }

    fn asked(&self) -> Vec<String> {
        self.mock.0.lock().unwrap().asked.clone()
    }

    fn sweep(&self, minutes: i64) {
        self.c()
            .sweep_forge_feed(Utc::now() + TimeDelta::minutes(minutes))
            .unwrap();
    }

    /// Run the card. Returns the outcome status and each goal the model got.
    fn run(&self, card: &str) -> (String, Vec<String>) {
        let goals = Arc::new(Mutex::new(Vec::new()));
        let capture = goals.clone();
        let outcome = run_card(
            self.c(),
            card,
            &CardRunPolicy {
                router_builder: Some(Box::new(move || {
                    let edit = ModelResponse::ToolCalls(vec![ToolCall {
                        id: "edit".into(),
                        name: "attributed_edit".into(),
                        arguments: json!({"path":"src/lib.rs",
                            "old_string":"{ 7 }","new_string":"{ 8 }"}),
                    }]);
                    let model = ScriptedModel::new(vec![edit, ModelResponse::Text("ok".into())]);
                    InferenceRouter::new(vec![Box::new(Recorder(model, capture.clone()))])
                })),
                ..CardRunPolicy::default()
            },
        )
        .unwrap();
        let goals = goals.lock().unwrap().clone();
        (outcome.status, goals)
    }

    /// Run the card with the configured provider, or with none.
    fn run_provider(&self, card: &str) {
        run_card(self.c(), card, &CardRunPolicy::default()).unwrap();
    }

    /// The goal of one more run, after new feedback `id` for the same card.
    fn goal_with_new_feedback(&self, card: &str, id: &str, minutes: i64) -> String {
        if self.status(card) == CardStatus::Blocked {
            self.c().board.unblock_card(card).unwrap();
        }
        self.push(
            id,
            EventKind::ChangesRequested,
            &format!("https://github.com/example/project/pull/1#{id}"),
        );
        // Later than the next poll of the earlier sweeps.
        self.sweep(minutes);
        let (status, goals) = self.run(card);
        let now = self.status(card);
        assert!(!goals.is_empty(), "no model call: {status} {now:?}");
        goals[0].clone()
    }

    fn status(&self, card: &str) -> CardStatus {
        self.c().board.card(card).unwrap().status
    }

    fn states(&self, session: &str) -> Vec<InjectionState> {
        let rows = self.c().sessions.injections(session).unwrap();
        rows.into_iter().map(|row| row.state).collect()
    }

    fn take(&self, session: &str) -> Option<String> {
        let taken = self.c().sessions.take_injection(session).unwrap();
        taken.map(|row| row.text)
    }

    fn settings(&self, enabled: bool, mode: &str) {
        let body = json!({"enabled":enabled,"interval_seconds":60,"mode":mode,"people":[]});
        let path = format!("/api/projects/{}/forge/activity", self.project);
        let (status, reply) = self
            .api()
            .handle_with_auth("PUT", &path, &body.to_string(), None);
        assert_eq!(status, 200, "{reply}");
    }

    fn notes(&self) -> Vec<String> {
        let (_, body) = self.api().handle("GET", "/api/notifications", "");
        serde_json::from_str::<Value>(&body)
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .filter(|n| n["title"].as_str().unwrap().starts_with("Forge: "))
            .map(|n| n["body"].as_str().unwrap().to_owned())
            .collect()
    }

    fn sql(&self, statement: &str) {
        let db = rusqlite::Connection::open(self.dir.join("forge.db")).unwrap();
        db.execute_batch(statement).unwrap();
    }

    /// The state that v0.5.2 left: no access record of a delivered event.
    fn upgrade(&mut self) {
        self.api = None;
        self.sql("DELETE FROM forge_access; DROP TABLE IF EXISTS forge_access_backfill;");
        self.api = Some(open(&self.dir, self.mock.clone()));
    }

    /// Change the stores while no controller runs, as an older release does.
    fn offline(&mut self, database: &str, statement: &str) {
        self.api = None;
        let db = rusqlite::Connection::open(self.dir.join(database)).unwrap();
        db.execute_batch(statement).unwrap();
        drop(db);
        self.api = Some(open(&self.dir, self.mock.clone()));
    }

    fn done(mut self) {
        self.api = None;
        std::fs::remove_dir_all(&self.dir).unwrap();
    }
}

#[test]
fn text_that_waited_over_an_upgrade_is_asked_for_and_kept() {
    let mut f = Fixture::new();
    let card = f.done_card(1);
    f.feedback(EventKind::ChangesRequested);
    f.sweep(0);
    assert_eq!(f.status(&card), CardStatus::Ready);
    f.upgrade();
    // No answer yet: the run waits.
    let (status, goals) = f.run(&card);
    assert_eq!((status.as_str(), goals.len()), ("waiting_for_admission", 0));
    assert_eq!(f.status(&card), CardStatus::Ready);
    f.sweep(3);
    assert!(f.asked().contains(&"helper".to_owned()));
    let (_, goals) = f.run(&card);
    assert!(goals[0].contains("> Feedback r1"), "{goals:?}");
    f.done();
}

#[test]
fn a_queued_entry_and_a_check_survive_an_upgrade() {
    let mut f = Fixture::new();
    let (_, session) = f.running_card(1);
    f.push(
        "c1",
        EventKind::Comment,
        "https://github.com/example/project/pull/1#c1",
    );
    f.push(
        "j1",
        EventKind::CheckFailed,
        "https://github.com/example/project/actions/runs/5/job/6",
    );
    f.sweep(0);
    assert_eq!(f.states(&session).len(), 2);
    f.upgrade();
    f.sweep(3);
    // The check asks for its run, so an outside run is not trusted by default.
    assert!(f.asked().contains(&"run:5".to_owned()), "{:?}", f.asked());
    assert!(f.asked().contains(&"helper".to_owned()));
    assert!(f.take(&session).unwrap().contains("Feedback c1"));
    f.done();
}

#[test]
fn an_entry_of_an_ended_session_is_closed_one_time() {
    for end in [SessionStatus::Failed, SessionStatus::Unknown] {
        let f = Fixture::new();
        let (card, session) = f.running_card(1);
        f.feedback(EventKind::Comment);
        f.sweep(0);
        assert_eq!(f.states(&session), [InjectionState::Pending]);
        f.c().sessions.set_status(&session, end).unwrap();
        f.c().board.request_review(&card).unwrap();
        f.sweep(6);
        assert_eq!(f.states(&session), [InjectionState::Rejected], "{end:?}");
        let notes = f.notes();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].contains("No run read"), "{notes:?}");
        let asked = f.asked().len();
        f.sweep(20);
        f.sweep(40);
        assert_eq!((f.notes().len(), f.asked().len()), (1, asked));
        f.done();
    }
}

#[test]
fn review_text_of_an_ended_session_goes_to_the_next_run() {
    let f = Fixture::new();
    let (card, session) = f.running_card(1);
    f.feedback(EventKind::ChangesRequested);
    f.sweep(0);
    f.c()
        .sessions
        .set_status(&session, SessionStatus::Failed)
        .unwrap();
    f.c().board.request_review(&card).unwrap();
    f.sweep(3);
    assert_eq!(f.states(&session), [InjectionState::Rejected]);
    assert_eq!(f.status(&card), CardStatus::Ready);
    let (_, goals) = f.run(&card);
    assert!(goals[0].contains("> Feedback r1"), "{goals:?}");
    assert!(f.notes().is_empty());
    f.done();
}

#[test]
fn text_for_a_finished_card_is_closed_one_time() {
    let f = Fixture::new();
    let card = f.done_card(1);
    f.feedback(EventKind::ChangesRequested);
    f.sweep(0);
    f.c().board.cancel(&card).unwrap();
    f.sweep(6);
    let notes = f.notes();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(notes[0].contains("No run read"), "{notes:?}");
    let asked = f.asked().len();
    f.sweep(20);
    f.sweep(40);
    assert_eq!((f.notes().len(), f.asked().len()), (1, asked));
    f.done();
}

#[test]
fn a_card_that_only_taken_back_feedback_made_ready_is_blocked() {
    let f = Fixture::new();
    let only = f.done_card(1);
    // Ready before the feedback: it has another reason to run.
    let other = f.card(2);
    f.c().board.ready(&other).unwrap();
    f.feedback(EventKind::ChangesRequested);
    f.sweep(0);
    assert_eq!(f.status(&only), CardStatus::Ready);
    f.settings(false, "collaborators");
    assert_eq!(f.status(&only), CardStatus::Blocked);
    assert_eq!(f.status(&other), CardStatus::Ready);
    // The operator lifts the block, and the card runs without the text.
    f.c().board.unblock_card(&only).unwrap();
    f.sweep(3);
    assert_eq!(f.status(&only), CardStatus::Ready);
    let (_, goals) = f.run(&only);
    assert!(
        !goals.is_empty() && !goals[0].contains("Feedback r1"),
        "{goals:?}"
    );
    f.done();
}

#[test]
fn a_run_start_with_refused_feedback_does_not_start_the_model() {
    let f = Fixture::new();
    let card = f.done_card(1);
    f.feedback(EventKind::ChangesRequested);
    f.sweep(0);
    // The settings narrow without a review of the waiting text.
    f.sql(
        "UPDATE forge_feed_settings SET payload=json_set(payload,'$.enabled',json('false'));
           INSERT OR IGNORE INTO forge_feed_settings SELECT project,
             '{\"enabled\":false,\"interval_seconds\":60,\"mode\":\"collaborators\",\"people\":[]}'
             FROM forge_activity LIMIT 1;",
    );
    let (status, goals) = f.run(&card);
    assert_eq!((status.as_str(), goals.len()), ("blocked", 0));
    assert_eq!(f.status(&card), CardStatus::Blocked);
    f.done();
}

#[test]
fn a_run_waits_while_the_forge_does_not_answer() {
    let f = Fixture::new();
    let card = f.done_card(1);
    f.feedback(EventKind::ChangesRequested);
    f.sweep(0);
    f.answer(Answer::Down);
    f.sweep(6);
    let (status, goals) = f.run(&card);
    assert_eq!((status.as_str(), goals.len()), ("waiting_for_admission", 0));
    assert_eq!(f.status(&card), CardStatus::Ready);
    f.answer(Answer::Writer);
    f.sweep(9);
    let (_, goals) = f.run(&card);
    assert!(goals[0].contains("> Feedback r1"), "{goals:?}");
    f.done();
}

#[test]
fn a_rate_limit_hold_keeps_the_last_answer() {
    let f = Fixture::new();
    let (_, session) = f.running_card(1);
    f.feedback(EventKind::Comment);
    f.sweep(0);
    f.answer(Answer::Limited);
    f.sweep(6);
    f.sweep(12);
    assert!(f.take(&session).unwrap().contains("Feedback r1"));
    assert!(f.notes().is_empty());
    f.done();
}

#[test]
fn a_waiting_entry_lets_the_others_pass() {
    let f = Fixture::new();
    let (_, session) = f.running_card(1);
    f.feedback(EventKind::Comment);
    f.sweep(0);
    f.answer(Answer::Down);
    f.sweep(6);
    f.c()
        .sessions
        .inject(&session, InjectionKind::Queue, "operator text")
        .unwrap();
    assert_eq!(f.take(&session).as_deref(), Some("operator text"));
    assert_eq!(f.take(&session), None);
    assert_eq!(
        f.states(&session),
        [InjectionState::Pending, InjectionState::Delivered]
    );
    f.answer(Answer::Writer);
    f.sweep(9);
    assert!(f.take(&session).unwrap().contains("Feedback r1"));
    f.done();
}

#[test]
fn an_answer_that_refuses_after_the_wait_takes_the_text_back() {
    let f = Fixture::new();
    let card = f.done_card(1);
    f.feedback(EventKind::ChangesRequested);
    f.sweep(0);
    f.answer(Answer::Down);
    f.sweep(6);
    f.answer(Answer::Stranger);
    f.sweep(9);
    assert_eq!(f.status(&card), CardStatus::Blocked);
    assert_eq!(f.notes().len(), 1);
    f.done();
}

#[test]
fn feedback_stays_until_a_model_reads_it() {
    let mut f = Fixture::new();
    let card = f.done_card(1);
    f.feedback(EventKind::ChangesRequested);
    f.sweep(0);
    // No provider is configured: the run ends without a model request.
    f.run_provider(&card);
    assert_eq!(f.status(&card), CardStatus::Blocked);
    f.sweep(3);
    f.c().board.unblock_card(&card).unwrap();
    let (status, goals) = f.run(&card);
    assert!(
        goals
            .first()
            .is_some_and(|goal| goal.contains("> Feedback r1")),
        "{status} {goals:?}"
    );
    // A model read it: it is not repeated, also after an upgrade of the
    // board records.
    let goal = f.goal_with_new_feedback(&card, "r2", 30);
    assert!(goal.contains("> Feedback r2"), "{goal}");
    assert!(!goal.contains("Feedback r1"), "{goal}");
    f.api = None;
    let db = rusqlite::Connection::open(f.dir.join("board.db")).unwrap();
    db.execute_batch("DROP TABLE forge_text_reads; DROP TABLE forge_tracked_attempts;")
        .unwrap();
    drop(db);
    f.api = Some(open(&f.dir, f.mock.clone()));
    let goal = f.goal_with_new_feedback(&card, "r3", 60);
    assert!(goal.contains("> Feedback r3"), "{goal}");
    assert!(!goal.contains("Feedback r1"), "{goal}");
    assert!(!goal.contains("Feedback r2"), "{goal}");
    f.done();
}

/// One reply of the loopback provider: status, content type and body.
type Reply = (u16, &'static str, &'static str);

const DOWN: Reply = (500, "application/json", "{}");
const REFUSED: Reply = (401, "application/json", "{}");
const BROKEN_STREAM: Reply = (
    200,
    "text/event-stream",
    "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n",
);
const TOOL_CALL: Reply = (
    200,
    "application/json",
    r#"{"choices":[{"message":{"content":null,"tool_calls":[{"id":"call-1","type":"function","function":{"name":"read","arguments":"{\"path\":\"src/lib.rs\"}"}}]},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#,
);

/// Serve the replies in order and then `DOWN`. Returns the endpoint and the
/// request bodies.
fn loopback(replies: Vec<Reply>) -> (String, Arc<Mutex<Vec<String>>>) {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let endpoint = format!("http://{}", server.server_addr());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    std::thread::spawn(move || {
        let mut replies = replies.into_iter();
        while let Ok(mut request) = server.recv() {
            let mut body = String::new();
            std::io::Read::read_to_string(request.as_reader(), &mut body).unwrap();
            sink.lock().unwrap().push(body);
            let (status, kind, reply) = replies.next().unwrap_or(DOWN);
            let header = tiny_http::Header::from_bytes("Content-Type", kind).unwrap();
            let _ = request.respond(
                tiny_http::Response::from_string(reply)
                    .with_status_code(status)
                    .with_header(header),
            );
        }
    });
    (endpoint, seen)
}

#[test]
fn only_a_send_that_a_model_can_have_read_takes_the_feedback() {
    // The replies (`None`: nothing listens), and whether the text stays.
    for (case, replies, kept) in [
        ("refused connection", None, true),
        ("401", Some(vec![REFUSED]), true),
        ("500", Some(vec![DOWN]), false),
        ("broken stream", Some(vec![BROKEN_STREAM]), false),
        ("401 after a reply", Some(vec![TOOL_CALL, REFUSED]), false),
    ] {
        let f = Fixture::new();
        let card = f.done_card(1);
        f.feedback(EventKind::ChangesRequested);
        f.sweep(0);
        let (endpoint, seen) = match replies.clone() {
            Some(replies) => loopback(replies),
            None => ("http://127.0.0.1:1".to_owned(), Default::default()),
        };
        f.c()
            .providers
            .create_with_protocol(
                "loopback",
                harness::provider_config::ProviderKind::Local,
                "model",
                Some(&endpoint),
                harness::provider_config::AuthSource::None,
                harness::provider_config::ProviderProtocol::OpenAI,
            )
            .unwrap();
        f.run_provider(&card);
        if let Some(replies) = replies {
            let seen = seen.lock().unwrap();
            assert!(seen.len() >= replies.len(), "{case}: {}", seen.len());
            assert!(seen[0].contains("Feedback r1"), "{case}");
        }
        // The next run uses the scripted model again.
        for mut provider in f.c().providers.list().unwrap() {
            provider.enabled = false;
            f.c().providers.upsert(&provider).unwrap();
        }
        let goal = f.goal_with_new_feedback(&card, "r2", 30);
        assert!(goal.contains("> Feedback r2"), "{case}: {goal}");
        assert_eq!(goal.contains("> Feedback r1"), kept, "{case}: {goal}");
        f.done();
    }
}

#[test]
fn an_acp_prompt_takes_the_feedback_and_a_failed_handshake_does_not() {
    const AGENT: &str = r#"
import json,sys
def reply(i,x): print(json.dumps(dict(jsonrpc='2.0',id=i,result=x)),flush=True)
for line in sys.stdin:
 m=json.loads(line); method=m.get('method',''); i=m.get('id')
 if method=='initialize':
  if @DIES@: sys.exit(1)
  reply(i,{'protocolVersion':1,'agentCapabilities':{'loadSession':False}})
 elif method=='session/new': reply(i,{'sessionId':'remote-1'})
 elif method=='session/prompt':
  open('prompt.txt','w').write(json.dumps(m['params']))
  reply(i,{'stopReason':'end_turn'})
"#;
    for (dies, kept) in [("True", true), ("False", false)] {
        let f = Fixture::new();
        let card = f.done_card(1);
        f.feedback(EventKind::ChangesRequested);
        f.sweep(0);
        f.c()
            .acp_agents
            .put(&harness::acp_client::AcpAgentRecord {
                name: "handover-agent".into(),
                command: "/usr/bin/python3".into(),
                args: vec![
                    "-I".into(),
                    "-c".into(),
                    AGENT.replace("@DIES@", dies).into(),
                ],
                env_names: Vec::new(),
            })
            .unwrap();
        let outcome = f
            .c()
            .auto_run_card_with(
                &card,
                3,
                Some(harness::acp_client::card::AcpCardTarget {
                    agent: "handover-agent".into(),
                    model_id: None,
                }),
            )
            .unwrap();
        let prompt = std::fs::read_to_string(f._repo.root.join("prompt.txt"));
        match prompt {
            Ok(prompt) => assert!(!kept && prompt.contains("Feedback r1"), "{prompt}"),
            Err(_) => assert!(kept, "no prompt: {:?}", outcome.error),
        }
        let goal = f.goal_with_new_feedback(&card, "r2", 30);
        assert!(goal.contains("> Feedback r2"), "{dies}: {goal}");
        assert_eq!(goal.contains("> Feedback r1"), kept, "{dies}: {goal}");
        f.done();
    }
}

#[test]
fn an_entry_that_an_older_release_left_moves_no_card() {
    let mut f = Fixture::new();
    let (done, first) = f.running_card(1);
    let (review, second) = f.running_card(2);
    f.feedback(EventKind::ChangesRequested);
    f.push(
        "k1",
        EventKind::CheckFailed,
        "https://github.com/example/project/pull/1#k1",
    );
    // One sweep queues both events of both cards. No later sweep runs before
    // the upgrade.
    f.sweep(0);
    for session in [&first, &second] {
        assert_eq!(f.states(session).len(), 2);
        f.c()
            .sessions
            .set_status(session, SessionStatus::Failed)
            .unwrap();
    }
    let board = &f.c().board;
    board.request_review(&done).unwrap();
    board.mark_done(&done).unwrap();
    board.request_review(&review).unwrap();
    f.upgrade();
    f.sweep(6);
    f.sweep(12);
    assert_eq!(f.status(&done), CardStatus::Done);
    assert_eq!(f.status(&review), CardStatus::Review);
    for session in [&first, &second] {
        assert_eq!(
            f.states(session),
            [InjectionState::Rejected, InjectionState::Rejected]
        );
    }
    // One notification for each card.
    assert_eq!(f.notes().len(), 2, "{:?}", f.notes());
    f.done();
}

#[test]
fn text_of_an_ended_session_does_not_undo_a_later_done() {
    let f = Fixture::new();
    let (card, session) = f.running_card(1);
    f.feedback(EventKind::ChangesRequested);
    f.sweep(0);
    f.c()
        .sessions
        .set_status(&session, SessionStatus::Failed)
        .unwrap();
    f.c().board.request_review(&card).unwrap();
    f.c().board.mark_done(&card).unwrap();
    f.sweep(3);
    assert_eq!(f.status(&card), CardStatus::Done);
    assert_eq!(f.states(&session), [InjectionState::Rejected]);
    assert_eq!(f.notes().len(), 1);
    f.done();
}

#[test]
fn an_entry_of_a_second_upgrade_is_asked_for_again() {
    let mut f = Fixture::new();
    f.upgrade();
    let (_, session) = f.running_card(1);
    f.feedback(EventKind::Comment);
    f.sweep(0);
    // The older release delivered it again without an access record.
    f.offline("forge.db", "DELETE FROM forge_access;");
    f.sweep(3);
    assert!(f.take(&session).is_some(), "{:?}", f.states(&session));
    f.done();
}

#[test]
fn a_run_of_an_older_release_took_the_feedback() {
    let mut f = Fixture::new();
    let card = f.done_card(1);
    f.feedback(EventKind::ChangesRequested);
    f.sweep(0);
    f.offline(
        "board.db",
        &format!(
            "INSERT INTO events (at,card_id,kind,detail)
             VALUES ('2026-01-01T00:00:00Z','{card}','attempt.reserved','attempt-older');"
        ),
    );
    let goal = f.goal_with_new_feedback(&card, "r2", 30);
    assert!(!goal.contains("Feedback r1"), "{goal}");
    f.done();
}

#[test]
fn a_damaged_record_does_not_stop_the_start() {
    let mut f = Fixture::new();
    let (_, session) = f.running_card(1);
    f.feedback(EventKind::Comment);
    f.sweep(0);
    f.offline(
        "forge.db",
        "DELETE FROM forge_access; DROP TABLE IF EXISTS forge_access_backfill;
         INSERT INTO forge_activity (id,card,project,at,payload,pending)
         SELECT 'bad-delivered',card,project,at,'{',0 FROM forge_activity LIMIT 1;
         INSERT INTO forge_activity (id,card,project,at,payload,pending)
         SELECT 'bad-pending',card,project,at,'{',1 FROM forge_activity LIMIT 1;",
    );
    f.sweep(3);
    assert!(f.take(&session).is_some());
    f.done();
}

#[test]
fn a_change_after_the_goal_is_built_stops_the_send() {
    for outage in [false, true] {
        let f = Fixture::new();
        let card = f.done_card(1);
        f.feedback(EventKind::ChangesRequested);
        f.sweep(0);
        let goals = Arc::new(Mutex::new(Vec::new()));
        let capture = goals.clone();
        let controller = f.c().clone();
        let mock = f.mock.clone();
        let path = format!("/api/projects/{}/forge/activity", f.project);
        let outcome = run_card(
            f.c(),
            &card,
            &CardRunPolicy {
                router_builder: Some(Box::new(move || {
                    // The goal exists, and no request was sent.
                    if outage {
                        mock.0.lock().unwrap().answer = Answer::Down;
                        controller
                            .sweep_forge_feed(Utc::now() + TimeDelta::minutes(6))
                            .unwrap();
                    } else {
                        let body = json!({"enabled":false,"interval_seconds":60,
                            "mode":"collaborators","people":[]});
                        let (status, reply) = Api::new(controller.clone()).handle_with_auth(
                            "PUT",
                            &path,
                            &body.to_string(),
                            None,
                        );
                        assert_eq!(status, 200, "{reply}");
                    }
                    let model = ScriptedModel::new(vec![ModelResponse::Text("ok".into())]);
                    InferenceRouter::new(vec![Box::new(Recorder(model, capture.clone()))])
                })),
                ..CardRunPolicy::default()
            },
        )
        .unwrap();
        assert!(goals.lock().unwrap().is_empty(), "the text was sent");
        let attempts = f.c().board.attempts(&card).unwrap();
        assert!(attempts.iter().all(|a| a.finished_at.is_some()));
        if outage {
            assert_eq!(outcome.status, "waiting_for_admission");
            assert_eq!(f.status(&card), CardStatus::Ready);
            f.answer(Answer::Writer);
            f.sweep(9);
            let (_, goals) = f.run(&card);
            assert!(goals[0].contains("> Feedback r1"), "{goals:?}");
        } else {
            assert_eq!(outcome.status, "blocked", "{:?}", outcome.error);
            assert_eq!(f.status(&card), CardStatus::Blocked);
        }
        f.done();
    }
}

#[test]
fn closed_text_stays_closed_over_later_starts_and_a_reopen() {
    for upgraded in [false, true] {
        let mut f = Fixture::new();
        let card = f.done_card(1);
        f.feedback(EventKind::ChangesRequested);
        f.sweep(0);
        // No run read the text before the card was finished.
        let board = &f.c().board;
        board.mark_running(&card).unwrap();
        board.request_review(&card).unwrap();
        board.mark_done(&card).unwrap();
        if upgraded {
            f.upgrade();
        }
        f.sweep(6);
        assert_eq!(f.notes().len(), 1, "{:?}", f.notes());
        for start in [12, 18] {
            // A notification of a later day has another ID.
            f.offline(
                "notifications.db",
                "UPDATE notifications SET id='earlier-' || id;",
            );
            f.sweep(start);
        }
        assert_eq!(f.notes().len(), 1, "{upgraded}: {:?}", f.notes());
        // Each delivered event is examined one time only.
        let db = rusqlite::Connection::open(f.dir.join("forge.db")).unwrap();
        let open_rows: i64 = db
            .query_row(
                "SELECT count(*) FROM forge_activity WHERE NOT pending AND NOT settled",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(open_rows, 0);
        drop(db);
        // New feedback reopens the card. It does not get the closed text.
        f.settings(true, "anyone");
        let goal = f.goal_with_new_feedback(&card, "r2", 40);
        assert!(goal.contains("> Feedback r2"), "{goal}");
        assert!(!goal.contains("> Feedback r1"), "{goal}");
        f.done();
    }
}
