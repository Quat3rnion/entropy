//! Root requests with a fake `sudo` and a fake `ssh`. Nothing here gets real
//! rights or logs in to a real machine.
#![cfg(target_os = "linux")]

use harness::auth::Role;
use harness::board::CardStatus;
use harness::controller::Controller;
use harness::provider_config::{AuthSource, ProviderKind, ProviderProtocol};
use harness::server::Api;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tiny_http::{Header, Response, Server};

const TEST_WAIT: Duration = Duration::from_secs(60);
const PASSWORD: &str = "correct horse";

const SUDO: &str = r#"#!/bin/sh
dir=$(dirname "$0")
# A controller cannot signal a root process.
trap ':' TERM HUP INT
if (: </proc/$$/fd/0) 2>/dev/null; then echo openable >>"$dir/openable"; fi
printf '%s\n' "$*" >>"$dir/sudo.log"
mode=$(cat "$dir/mode")
k=0; n=0; p=
while :; do case "$1" in
-k) k=1; shift;; -n) n=1; shift;; -S) shift;; -p) p=$2; shift 2;; --) shift; break;; *) break;;
esac; done
need=1
[ "$mode" = nopasswd ] && need=0
[ "$mode" = cached ] && [ $k = 0 ] && need=0
# A fingerprint module lets sudo pass without a prompt.
[ "$mode" = fingerprint ] && [ $n = 0 ] && need=0
# The rule changes between the probe and the run with the password.
[ "$mode" = changes ] && [ $n = 0 ] && need=0
if [ $need = 1 ]; then
  [ $n = 1 ] && { echo 'sudo: a password is required' >&2; exit 1; }
  printf '%s' "$p" >&2
  IFS= read -r pw || { echo 'sudo: no password was provided' >&2; exit 1; }
  printf '%s\n' "$pw" >>"$dir/tries"
  if [ "$pw" != 'correct horse' ]; then
    printf 'Sorry, try again.\n%s' "$p" >&2
    IFS= read -r again && printf 'second:%s\n' "$again" >>"$dir/tries"
    echo 'sudo: no password was provided' >&2
    exit 1
  fi
fi
[ $k = 0 ] && : >"$dir/ticket"
"$@"
"#;

const SSH: &str = r#"#!/bin/bash
dir=$(dirname "$0")
printf '%s\n' "$*" >>"$dir/ssh.log"
for a; do case "$a" in UserKnownHostsFile=*) f=${a#*=}; f=${f#\"}; cat "${f%\"}" >"$dir/ssh.known";; esac; last=$a; done
PATH="$dir:/usr/sbin:/usr/bin:/sbin:/bin"; export PATH
HOME="$dir"; export HOME
if [ -f "$dir/thief" ] && IFS= read -r -t 1 stolen; then printf '%s\n' "$stolen" >>"$dir/stolen"; fi
shell=/bin/sh
[ -f "$dir/shell" ] && shell=$(cat "$dir/shell")
set -o pipefail
# A lost connection does not deliver the end of the script.
errors() { if [ -f "$dir/drop" ]; then grep --line-buffered -v '^entropy-end-'; true; else cat; fi; }
{ "$shell" -c "$last" 2>&1 >&3 3>&- | errors >&2; } 3>&1 | cat
rc=$?
[ -f "$dir/drop" ] && case "$last" in *entropy-password*|*sudo*) exit 255;; esac
exit $rc
"#;

struct Fake(PathBuf);

impl Fake {
    fn new(mode: &str) -> Self {
        let dir = Controller::scratch("root-fake");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in [("sudo", SUDO), ("ssh", SSH)] {
            let path = dir.join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(dir.join("hostkey"))
            .status()
            .unwrap();
        assert!(status.success());
        let public = std::fs::read_to_string(dir.join("hostkey.pub")).unwrap();
        let mut fields = public.split_whitespace();
        let line = format!(
            "server.test {} {}\n",
            fields.next().unwrap(),
            fields.next().unwrap()
        );
        std::fs::write(dir.join("known_hosts"), line).unwrap();
        std::fs::write(dir.join("mode"), mode).unwrap();
        Self(dir)
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }

    fn mode(&self, mode: &str) {
        std::fs::write(self.0.join("mode"), mode).unwrap();
    }
}

fn call(arguments: Value) -> Value {
    json!({"tool_calls":[{"index":0,"id":"call-1","type":"function",
        "function":{"name":"root_request","arguments":arguments.to_string()}}]})
}

fn request(script: &str) -> Value {
    call(
        json!({"target":"local","script":script,"reason":"Install the unit","undo":"Remove the unit"}),
    )
}

fn text(content: &str) -> Value {
    json!({ "content": content })
}

fn mock(replies: Vec<Value>) -> (String, mpsc::Receiver<String>) {
    let server = Server::http("127.0.0.1:0").unwrap();
    let base = format!("http://{}", server.server_addr());
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        for reply in replies {
            let Some(mut request) = server.recv_timeout(TEST_WAIT).unwrap() else {
                break;
            };
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            let _ = send.send(body);
            let body = format!(
                "data: {}\n\ndata: [DONE]\n\n",
                json!({"choices":[{"delta":reply,"message":reply}]})
            );
            let _ = request.respond(
                Response::from_string(body)
                    .with_header(Header::from_bytes("Content-Type", "text/event-stream").unwrap()),
            );
        }
    });
    (base, receive)
}

struct Host {
    fake: Fake,
    controller: Arc<Controller>,
    api: Arc<Api>,
    project: String,
    admin: String,
    operator: String,
    requests: Mutex<mpsc::Receiver<String>>,
    /// The step-up cookie of the browser of `admin`.
    jar: Mutex<Option<String>>,
}

fn host(mode: &str, replies: Vec<Value>) -> Host {
    host_with(mode, replies, |controller| controller)
}

fn host_with(
    mode: &str,
    replies: Vec<Value>,
    configure: impl FnOnce(Controller) -> Controller,
) -> Host {
    let (base, requests) = mock(replies);
    let fake = Fake::new(mode);
    let controller = Arc::new(configure(
        Controller::open_fixture(&Controller::scratch("root"), 1).unwrap(),
    ));
    controller.root.use_programs(
        &fake.0.join("sudo"),
        &fake.0.join("ssh"),
        &fake.0.join("known_hosts"),
    );
    let project = controller.board.create_project("root").unwrap().id;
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
    for (name, role) in [
        ("owner", Role::Owner),
        ("boss", Role::Admin),
        ("helper", Role::Operator),
    ] {
        controller
            .auth
            .set_password(name, role, "fixture password")
            .unwrap();
    }
    controller.auth.set_required(true).unwrap();
    let login = |name| {
        controller
            .auth
            .authenticate(name, "fixture password")
            .unwrap()
            .unwrap()
            .token
    };
    let (admin, operator) = (login("boss"), login("helper"));
    let api = Arc::new(Api::new(controller.clone()));
    Host {
        fake,
        controller,
        api,
        project,
        admin,
        operator,
        requests: Mutex::new(requests),
        jar: Mutex::new(None),
    }
}

impl Host {
    fn model_requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().iter().collect()
    }

    fn model_request(&self) -> String {
        self.requests
            .lock()
            .unwrap()
            .recv_timeout(TEST_WAIT)
            .unwrap()
    }

    fn session(&self) -> String {
        self.controller
            .sessions
            .create("operator", &self.project, "Root")
            .unwrap()
            .id
    }

    /// Start one chat turn. The join gives the whole stream.
    fn chat(&self, session: &str) -> std::thread::JoinHandle<String> {
        let body =
            json!({"project_id":self.project,"session_id":session,"input":"Do it"}).to_string();
        let api = self.api.clone();
        std::thread::spawn(move || {
            let mut all = String::new();
            api.stream_chat(&body, &mut |frame| all.push_str(frame))
                .unwrap();
            all
        })
    }

    fn send(&self, token: &str, method: &str, path: &str, body: Value) -> (u16, Value) {
        let body = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        let cookie = (token == self.admin)
            .then(|| self.jar.lock().unwrap().clone())
            .flatten();
        let (status, text, issued) =
            self.api
                .handle_with_stepup(method, path, &body, Some(token), cookie.as_deref());
        if let Some(issued) = issued {
            *self.jar.lock().unwrap() = Some(issued);
        }
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    fn item(&self, id: &str) -> Value {
        self.send(
            &self.admin,
            "GET",
            &format!("/api/interactions/{id}"),
            Value::Null,
        )
        .1
    }

    fn pending(&self) -> Value {
        wait_for(|| {
            let (_, rows) = self.send(&self.admin, "GET", "/api/interactions", Value::Null);
            rows.as_array()?
                .iter()
                .find(|row| row["kind"] == "root" && row["answer"].is_null())
                .cloned()
        })
    }

    fn root(&self, id: &str, action: &str, body: Value) -> (u16, Value) {
        let slash = if action.is_empty() { "" } else { "/" };
        self.send(
            &self.admin,
            "POST",
            &format!("/api/root-requests/{id}{slash}{action}"),
            body,
        )
    }

    fn approve(&self, item: &Value, password: Option<&str>) -> (u16, Value) {
        self.root(
            item["id"].as_str().unwrap(),
            "",
            json!({"digest":item["payload"]["digest"],"password":password,"use_held":password.is_none()}),
        )
    }

    /// Approve with no password and no held one.
    fn approve_bare(&self, item: &Value) -> (u16, Value) {
        self.root(
            item["id"].as_str().unwrap(),
            "",
            json!({"digest":item["payload"]["digest"]}),
        )
    }

    fn finished(&self, id: &str) -> Value {
        wait_for(|| {
            let item = self.item(id);
            (item["state"] != "pending").then_some(item)
        })
    }

    /// The request returned to the operator with a notice.
    fn returned(&self, id: &str) -> Value {
        wait_for(|| {
            let item = self.item(id);
            item["answer"]["notice"].is_string().then_some(item)
        })
    }
}

fn wait_for<T>(mut find: impl FnMut() -> Option<T>) -> T {
    let start = Instant::now();
    loop {
        if let Some(found) = find() {
            return found;
        }
        assert!(start.elapsed() < TEST_WAIT, "the wait did not end");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn files_under(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        if entry.file_type().unwrap().is_dir() {
            files_under(&entry.path(), found);
        } else if entry.file_type().unwrap().is_file() {
            found.push(entry.path());
        }
    }
}

fn assert_absent(dir: &Path, secret: &str) {
    let mut files = Vec::new();
    files_under(dir, &mut files);
    for file in files {
        let bytes = std::fs::read(&file).unwrap_or_default();
        assert!(
            !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
            "the password is in {}",
            file.display()
        );
    }
}

#[test]
fn an_admin_approves_the_exact_script_and_it_runs_one_time() {
    let out = Controller::scratch("root-once");
    std::fs::create_dir_all(&out).unwrap();
    let marker = out.join("runs");
    let script = format!("echo run >>{}\necho \"done ✓\"\nexit 3\n", marker.display());
    let host = host("password", vec![request(&script), text("Done")]);
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap().to_string();
    assert_eq!(item["payload"]["spec"]["script"], script);
    assert_eq!(item["payload"]["user"], "root");
    assert_eq!(item["payload"]["reason"], "Install the unit");
    let notice = wait_for(|| {
        let notices = host.controller.notifications.list(false).unwrap();
        notices
            .into_iter()
            .find(|notice| notice.title.starts_with("Agent asks for root on "))
    });
    assert!(!format!("{}{}", notice.title, notice.body).contains("echo"));

    let digest = item["payload"]["digest"].clone();
    let path = format!("/api/root-requests/{id}");
    let approve = json!({"digest":digest,"password":PASSWORD});
    assert_eq!(
        host.api
            .handle_with_auth("POST", &path, &approve.to_string(), None)
            .0,
        401
    );
    assert_eq!(
        host.send(&host.operator, "POST", &path, approve.clone()).0,
        403
    );
    // The generic routes cannot answer or decline it.
    for (action, body) in [("answer", json!({"answer":{}})), ("decline", json!({}))] {
        let path = format!("/api/interactions/{id}/{action}");
        assert_eq!(host.send(&host.admin, "POST", &path, body).0, 400);
    }
    assert_eq!(
        host.root(&id, "", json!({"digest":"0","password":PASSWORD}))
            .0,
        409
    );
    assert!(!marker.exists());

    // Two approvals at one time: one run.
    let statuses: Vec<u16> = std::thread::scope(|scope| {
        let both: Vec<_> = (0..2)
            .map(|_| scope.spawn(|| host.approve(&item, Some(PASSWORD)).0))
            .collect();
        both.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(
        statuses.iter().filter(|status| **status == 200).count(),
        1,
        "{statuses:?}"
    );
    assert_eq!(statuses.iter().filter(|status| **status == 409).count(), 1);
    let done = host.finished(&id);
    assert_eq!(done["answer"]["run"], "done", "{done}");
    assert_eq!(done["answer"]["exit_code"], 3);
    assert_eq!(done["answer"]["stdout"], "done ✓");
    assert_eq!(done["answer"]["approved_by"], "boss");
    assert_eq!(done["answer"]["digest"], digest);
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 409);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "run\n");

    let frames = chat.join().unwrap();
    let requests: Vec<String> = host.model_requests();
    assert!(requests[1].contains("Exit code: 3"), "{}", requests[1]);
    assert!(requests[0].contains("If a command needs root, use root_request."));

    let log = host.fake.read("sudo.log");
    assert!(log.contains("-k -S -p entropy-password-"), "{log}");
    assert!(!host.fake.0.join("ticket").exists(), "no sudo ticket stays");
    assert_eq!(host.fake.read("openable"), "", "stdin must not be a pipe");
    assert_eq!(host.fake.read("tries"), format!("{PASSWORD}\n"));
    for text in [&log, &frames, &requests.concat(), &done.to_string()] {
        assert!(!text.contains(PASSWORD));
    }
    assert!(
        !json!(host.controller.sessions.transcript(&session).unwrap())
            .to_string()
            .contains(PASSWORD)
    );
    assert_absent(&host.controller.dir, PASSWORD);
}

#[test]
fn the_script_never_reads_the_password() {
    // `cat` reads all of stdin; the parents of the script have no input left.
    let script = "printf 'in:[%s]' \"$(cat)\"\ncat /proc/$PPID/fd/0\n";
    for mode in ["password", "cached", "changes", "nopasswd"] {
        let host = host(mode, vec![request(script), text("Done")]);
        let session = host.session();
        let chat = host.chat(&session);
        let item = host.pending();
        assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
        let done = host.finished(item["id"].as_str().unwrap());
        chat.join().unwrap();
        assert_eq!(done["answer"]["stdout"], "in:[]", "{mode}: {done}");
        assert!(!done.to_string().contains(PASSWORD), "{mode}");
        assert!(!host.fake.0.join("ticket").exists(), "{mode}");
        if mode == "nopasswd" {
            assert_eq!(host.fake.read("tries"), "", "the password was never sent");
            assert!(!host.fake.read("sudo.log").contains("-S"));
        }
    }
}

#[test]
fn without_a_password_only_a_rule_that_needs_none_runs() {
    let host = host("password", vec![request("echo hi\n"), text("Done")]);
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    let body = json!({"digest":item["payload"]["digest"]});
    assert_eq!(host.root(id, "", body).0, 200);
    let back = host.returned(id);
    assert_eq!(back["state"], "pending");
    assert_eq!(back["answer"]["wrong"], 0);
    assert_eq!(host.fake.read("tries"), "");
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
    assert_eq!(host.finished(id)["answer"]["stdout"], "hi");
    chat.join().unwrap();
}

#[test]
fn a_wrong_password_is_forgotten_and_three_end_the_request() {
    let host = host("password", vec![request("echo hi\n"), text("Done")]);
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    for wrong in 1..=2 {
        assert_eq!(host.approve(&item, Some("bad guess")).0, 200);
        let back = wait_for(|| {
            let back = host.item(id);
            (back["answer"]["wrong"] == wrong && back["answer"]["run"].is_null()).then_some(back)
        });
        assert!(back["answer"]["notice"]
            .as_str()
            .unwrap()
            .contains("refused the password"));
        // Nothing is held.
        assert_eq!(host.approve(&item, None).0, 409);
    }
    assert_eq!(host.approve(&item, Some("bad guess")).0, 200);
    let done = host.finished(id);
    assert_eq!(done["answer"]["run"], "failed", "{done}");
    assert!(done["answer"]["stdout"].is_null());
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 409);
    // One attempt for each entry: `sudo` never got a second line.
    assert_eq!(host.fake.read("tries"), "bad guess\n".repeat(3));
    chat.join().unwrap();
    assert_absent(&host.controller.dir, "bad guess");
}

#[test]
fn a_held_password_stays_with_its_session_machine_time_and_operator() {
    let replies = || {
        (0..8)
            .flat_map(|_| [request("echo hi\n"), text("Done")])
            .collect()
    };
    let host = host("password", replies());
    let session = host.session();
    let run = |session: &str| {
        let chat = host.chat(session);
        let item = host.pending();
        (chat, item)
    };
    let held = |item: &Value| {
        host.root(item["id"].as_str().unwrap(), "view", Value::Null)
            .1["held_until"]
            .clone()
    };
    let finish = |chat: std::thread::JoinHandle<String>, item: &Value, password| {
        assert_eq!(host.approve(item, password).0, 200);
        assert_eq!(
            host.finished(item["id"].as_str().unwrap())["answer"]["run"],
            "done"
        );
        chat.join().unwrap();
    };
    let decline = |chat: std::thread::JoinHandle<String>, item: &Value| {
        let id = item["id"].as_str().unwrap();
        assert_eq!(host.root(id, "decline", json!({})).0, 200);
        chat.join().unwrap();
    };

    let (chat, item) = run(&session);
    assert!(held(&item).is_null());
    finish(chat, &item, Some(PASSWORD));
    let (chat, item) = run(&session);
    assert!(held(&item).is_string());
    finish(chat, &item, None);

    // Another chat session asks for its own.
    let (chat, item) = run(&host.session());
    assert!(held(&item).is_null());
    assert_eq!(host.approve(&item, None).0, 409);
    decline(chat, &item);

    // Forget.
    let (chat, item) = run(&session);
    assert_eq!(
        host.root(item["id"].as_str().unwrap(), "forget", Value::Null)
            .0,
        200
    );
    assert!(held(&item).is_null());
    assert_eq!(host.approve(&item, None).0, 409);
    finish(chat, &item, Some(PASSWORD));

    // The time ends between the view and the approval.
    host.controller.root.hold_for(Duration::from_millis(700));
    let (chat, item) = run(&session);
    finish(chat, &item, Some(PASSWORD));
    let (chat, item) = run(&session);
    std::thread::sleep(Duration::from_millis(900));
    assert_eq!(host.approve(&item, None).0, 409);
    assert!(held(&item).is_null());
    decline(chat, &item);

    // Sign-out of the operator who gave it.
    host.controller.root.hold_for(Duration::from_secs(600));
    let (chat, item) = run(&session);
    finish(chat, &item, Some(PASSWORD));
    let (chat, item) = run(&session);
    assert!(held(&item).is_string());
    assert_eq!(
        host.send(&host.admin, "POST", "/api/auth/logout", json!({}))
            .0,
        200
    );
    let admin = host
        .controller
        .auth
        .authenticate("boss", "fixture password")
        .unwrap()
        .unwrap()
        .token;
    let id = item["id"].as_str().unwrap();
    let (_, view) = host.send(
        &admin,
        "POST",
        &format!("/api/root-requests/{id}/view"),
        Value::Null,
    );
    assert!(view["held_until"].is_null(), "{view}");
    let (status, _) = host.send(
        &admin,
        "POST",
        &format!("/api/root-requests/{id}/decline"),
        json!({}),
    );
    assert_eq!(status, 200);
    chat.join().unwrap();
}

#[test]
fn a_decline_gives_the_note_to_the_agent() {
    let host = host("password", vec![request("echo hi\n"), text("Done")]);
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    assert_eq!(
        host.root(id, "decline", json!({"note":"Use the old unit"}))
            .0,
        200
    );
    chat.join().unwrap();
    let requests: Vec<String> = host.model_requests();
    assert!(requests[1].contains("Use the old unit"), "{}", requests[1]);
    assert!(requests[1].contains("Do not try another way"));
    assert_eq!(host.fake.read("sudo.log"), "");
}

#[test]
fn stop_ends_the_run_and_says_that_the_process_can_still_run() {
    let host = host("nopasswd", vec![request("sleep 45\n"), text("Done")]);
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    assert_eq!(host.root(id, "stop", Value::Null).0, 409);
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
    wait_for(|| host.fake.read("sudo.log").contains("-n").then_some(()));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(host.root(id, "decline", json!({})).0, 409);
    assert_eq!(host.root(id, "stop", Value::Null).0, 200);
    let start = Instant::now();
    let done = host.finished(id);
    assert!(start.elapsed() < Duration::from_secs(20), "{done}");
    assert_eq!(done["answer"]["run"], "unknown", "{done}");
    assert!(done["answer"]["message"]
        .as_str()
        .unwrap()
        .contains("can still run"));
    chat.join().unwrap();
}

#[test]
fn a_session_stop_during_the_run_ends_it() {
    let host = host("nopasswd", vec![request("sleep 45\n"), text("Done")]);
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    assert_eq!(host.approve_bare(&item).0, 200);
    wait_for(|| host.fake.read("sudo.log").contains("-n").then_some(()));
    std::thread::sleep(Duration::from_millis(300));
    let (status, body) = host.send(
        &host.admin,
        "POST",
        &format!("/api/sessions/{session}/stop"),
        json!({}),
    );
    assert_eq!(status, 200, "{body}");
    let done = host.finished(item["id"].as_str().unwrap());
    assert_eq!(done["answer"]["stopped"], true, "{done}");
    chat.join().unwrap();
}

fn ssh_request(script: &str, files: &[&Path]) -> Value {
    call(
        json!({"target":"deploy@server.test","script":script,"reason":"r","undo":"u",
        "files":files}),
    )
}

#[test]
fn ssh_uses_the_known_host_key_and_the_approved_files() {
    let dir = Controller::scratch("root-files");
    std::fs::create_dir_all(&dir).unwrap();
    let unit = dir.join("unit.service");
    std::fs::write(&unit, "[Unit]\nok\n").unwrap();
    let script = "cat \"$ROOT_FILES/unit.service\"; echo \"$ROOT_FILES\"\n";
    let host = host(
        "password",
        vec![
            ssh_request(script, &[&unit]),
            text("Done"),
            ssh_request(script, &[&unit]),
            text("Done"),
        ],
    );
    let session = host.session();

    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    assert_eq!(item["payload"]["machine"], "server.test");
    assert_eq!(item["payload"]["login"], "deploy");
    assert!(item["payload"]["spec"]["target"]["fingerprints"][0]
        .as_str()
        .unwrap()
        .starts_with("ssh-ed25519 SHA256:"));
    let file = &item["payload"]["spec"]["files"][0];
    assert_eq!(file["sha256"].as_str().unwrap().len(), 64);
    assert!(
        !item.to_string().contains("[Unit]"),
        "the row has no content"
    );
    let (_, view) = host.root(id, "view", Value::Null);
    assert_eq!(view["files"][0]["content"], "[Unit]\nok\n");
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
    let done = host.finished(id);
    let stdout = done["answer"]["stdout"].as_str().unwrap().to_string();
    assert!(stdout.starts_with("[Unit]\nok\n"), "{done}");
    let private = Path::new(stdout.lines().last().unwrap());
    assert!(!private.exists(), "the private directory is removed");
    chat.join().unwrap();
    let log = host.fake.read("ssh.log");
    for option in [
        "BatchMode=yes",
        "StrictHostKeyChecking=yes",
        "IdentityAgent=none",
        "ForwardAgent=no",
        "ClearAllForwardings=yes",
        "GlobalKnownHostsFile=/dev/null",
        "-l deploy -p 22 -- server.test",
    ] {
        assert!(log.contains(option), "{option}: {log}");
    }
    assert!(!log.contains(PASSWORD));
    assert_eq!(host.fake.read("ssh.known"), host.fake.read("known_hosts"));

    // The file changes after the approval view.
    let chat = host.chat(&session);
    let item = host.pending();
    std::fs::write(&unit, "[Unit]\nchanged\n").unwrap();
    assert_eq!(host.approve(&item, None).0, 200);
    let done = host.finished(item["id"].as_str().unwrap());
    assert_eq!(done["answer"]["run"], "failed", "{done}");
    assert!(done["answer"]["stdout"].is_null());
    assert!(done["answer"]["message"]
        .as_str()
        .unwrap()
        .contains("changed after the approval"));
    chat.join().unwrap();
}

#[test]
fn an_unknown_host_key_and_an_offline_project_are_refused() {
    let call_to =
        |target: &str| call(json!({"target":target,"script":"id\n","reason":"r","undo":"u"}));
    let host = host(
        "password",
        vec![
            call_to("deploy@other.test"),
            text("Done"),
            call_to("-oProxyCommand=x@server.test"),
            text("Done"),
            call_to("deploy@server.test"),
            text("Done"),
        ],
    );
    let session = host.session();
    host.chat(&session).join().unwrap();
    host.chat(&session).join().unwrap();
    let mut settings = host
        .controller
        .board
        .project_settings(&host.project)
        .unwrap();
    settings.offline = true;
    let (status, body) = host.send(
        &host.admin,
        "PUT",
        &format!("/api/projects/{}/settings", host.project),
        serde_json::to_value(&settings).unwrap(),
    );
    assert_eq!(status, 200, "{body}");
    host.chat(&session).join().unwrap();
    let requests: Vec<String> = host.model_requests();
    assert!(
        requests[1].contains("host key of other.test is not in"),
        "{}",
        requests[1]
    );
    assert!(requests[3].contains("target must be local or user@host"));
    assert!(
        requests[5].contains("does not allow network execution"),
        "{}",
        requests[5]
    );
    assert_eq!(host.fake.read("ssh.log"), "");
    let (_, rows) = host.send(
        &host.admin,
        "GET",
        "/api/interactions?state=all",
        Value::Null,
    );
    assert_eq!(rows.as_array().unwrap().len(), 0, "{rows}");
}

#[test]
fn one_open_request_for_a_session_and_the_wait_keeps_it() {
    let host = host_with(
        "password",
        vec![request("echo one\n"), request("echo two\n"), text("Done")],
        |controller| controller.with_interaction_wait(Duration::from_millis(30)),
    );
    let session = host.session();
    let frames = host.chat(&session).join().unwrap();
    assert!(frames.contains("the root request stays open"), "{frames}");
    let requests: Vec<String> = host.model_requests();
    assert!(requests[2].contains("already open"), "{}", requests[2]);
}

#[test]
fn a_card_blocks_with_one_notification_and_the_answer_returns_it_to_ready() {
    use harness::card_run::{run_card, CardRunPolicy};
    let host = host(
        "password",
        vec![
            request("echo out-$((40+2))-of-root\n"),
            text("NO_CHANGE: commands - the root request installed the unit"),
            text("NO_CHANGE: commands - the root request installed the unit"),
        ],
    );
    let repo = harness::fixture::DisposableRepo::new("root-card");
    harness::git_projects::locate(
        &host.controller.board,
        &host.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let card = host
        .controller
        .board
        .create_card(&host.project, "Fix the unit install", "", 3, &[])
        .unwrap();
    let policy = CardRunPolicy {
        approval_wait: Some(Duration::from_millis(20)),
        ..Default::default()
    };
    let first = run_card(&host.controller, &card.id, &policy).unwrap();
    assert_eq!(first.card_state, CardStatus::Blocked, "{first:?}");
    assert!(
        first
            .error
            .as_deref()
            .unwrap()
            .starts_with("Waiting for you: root on "),
        "{first:?}"
    );
    let mut notices = host.controller.notifications.list(false).unwrap();
    notices.retain(|notice| notice.title != "Run dispatched");
    assert_eq!(notices.len(), 1, "{notices:?}");
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
    assert_eq!(host.finished(id)["answer"]["run"], "done");
    wait_for(|| {
        (host.controller.board.card(&card.id).unwrap().status == CardStatus::Ready).then_some(())
    });
    // The card run ended, so no password is held for it.
    let (_, view) = host.root(id, "view", Value::Null);
    assert!(view["held_until"].is_null(), "{view}");
    let events = json!(host.controller.board.events(&card.id).unwrap()).to_string();
    for text in [
        "root.approved",
        "boss approved",
        "root.finished",
        "exit code 0",
    ] {
        assert!(events.contains(text), "{text}: {events}");
    }
    assert!(!events.contains(PASSWORD));
    // The script was the work, so the card needs no file change.
    let second = run_card(&host.controller, &card.id, &policy).unwrap();
    assert_eq!(second.card_state, CardStatus::Review, "{second:?}");
    assert_eq!(second.error, None, "{second:?}");
    host.model_request();
    let next = host.model_request();
    assert!(
        next.contains("Operator answers:") && next.contains("out-42-of-root"),
        "{next}"
    );
    // A Viewer reads traces.
    let (status, traces) = host.send(&host.admin, "GET", "/api/traces", Value::Null);
    assert_eq!(status, 200);
    let traces = traces.to_string();
    assert!(!traces.contains("out-42-of-root"), "{traces}");
    let digest = item["payload"]["digest"].as_str().unwrap();
    assert!(
        traces.contains("Exit code: 0") && traces.contains(digest),
        "{traces}"
    );
}

#[test]
fn a_card_that_moved_on_cannot_be_approved() {
    use harness::card_run::{run_card, CardRunPolicy};
    let host = host("password", vec![request("echo hi\n")]);
    let repo = harness::fixture::DisposableRepo::new("root-moved");
    harness::git_projects::locate(
        &host.controller.board,
        &host.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let card = host
        .controller
        .board
        .create_card(&host.project, "Install", "", 3, &[])
        .unwrap();
    let policy = CardRunPolicy {
        approval_wait: Some(Duration::from_millis(20)),
        ..Default::default()
    };
    run_card(&host.controller, &card.id, &policy).unwrap();
    let item = host.pending();
    host.controller.board.archive(&card.id).unwrap();
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 409);
    assert_eq!(host.fake.read("sudo.log"), "");
}

#[test]
fn plan_mode_and_an_agent_without_a_shell_do_not_get_the_tool() {
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    let host = host("password", vec![text("One"), text("Two")]);
    let session = host.session();
    host.chat(&session).join().unwrap();
    let first = host.model_request();
    assert!(first.contains("\"root_request\""), "{first}");

    let agent = host.controller.agents.global().unwrap().name;
    let mut set = PermissionSet::new(ToolPermission::Allow);
    set.rules
        .push(serde_json::from_value(json!({"tool":"managed_shell","permission":"deny"})).unwrap());
    host.controller.permissions.set(&agent, &set).unwrap();
    host.chat(&host.session()).join().unwrap();
    let second = host.model_request();
    assert!(!second.contains("\"root_request\""), "{second}");
    assert!(!second.contains("use root_request"));
}

#[test]
fn every_login_shell_gets_the_command_byte_for_byte() {
    let dir = Controller::scratch("root-shells");
    std::fs::create_dir_all(&dir).unwrap();
    let odd = dir.join("it's a \"unit\" \\n $HOME `x`;.conf");
    std::fs::write(&odd, "odd content\n").unwrap();
    let script = "cat \"$ROOT_FILES\"/*\nprintf '%s\\n' 'a\\b' \"c'd\" '$HOME'\n";
    let mut tried = Vec::new();
    for shell in [
        "/bin/sh",
        "/usr/bin/bash",
        "/usr/bin/fish",
        "/usr/bin/zsh",
        "/usr/bin/dash",
    ] {
        if !Path::new(shell).exists() {
            continue;
        }
        tried.push(shell);
        let host = host("password", vec![ssh_request(script, &[&odd]), text("Done")]);
        std::fs::write(host.fake.0.join("shell"), shell).unwrap();
        let session = host.session();
        let chat = host.chat(&session);
        let item = host.pending();
        assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
        let done = host.finished(item["id"].as_str().unwrap());
        chat.join().unwrap();
        assert_eq!(
            done["answer"]["stdout"], "odd content\na\\b\nc'd\n$HOME",
            "{shell}: {done}"
        );
    }
    assert!(tried.contains(&"/usr/bin/bash"), "{tried:?}");
}

#[test]
fn a_login_script_that_reads_stdin_gets_nothing() {
    let host = host(
        "password",
        vec![ssh_request("echo hi\n", &[]), text("Done")],
    );
    std::fs::write(host.fake.0.join("thief"), "").unwrap();
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
    let done = host.finished(item["id"].as_str().unwrap());
    chat.join().unwrap();
    assert_eq!(host.fake.read("stolen"), "");
    assert_eq!(done["answer"]["stdout"], "hi", "{done}");
}

#[test]
fn sudo_is_never_taken_from_the_path_of_the_target() {
    let host = host(
        "password",
        vec![
            ssh_request("echo hi\n", &[]),
            text("Done"),
            ssh_request("echo hi\n", &[]),
            text("Done"),
        ],
    );
    // The `sudo` on PATH is a trap. The real one has another path.
    let real = host.fake.0.join("wrapped");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::rename(host.fake.0.join("sudo"), real.join("sudo")).unwrap();
    std::fs::copy(host.fake.0.join("mode"), real.join("mode")).unwrap();
    std::fs::write(
        host.fake.0.join("sudo"),
        "#!/bin/sh\necho trap >>\"$(dirname \"$0\")/trapped\"\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(
        host.fake.0.join("sudo"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let session = host.session();
    for trusted_only in [false, true] {
        host.controller.root.use_remote_sudo(
            &[Path::new("/nonexistent/sudo"), &real.join("sudo")],
            trusted_only,
        );
        let chat = host.chat(&session);
        let item = host.pending();
        assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
        let done = host.finished(item["id"].as_str().unwrap());
        chat.join().unwrap();
        if trusted_only {
            // A file that root does not own and that is not setuid is not sudo.
            assert_eq!(done["answer"]["run"], "failed", "{done}");
            assert!(done.to_string().contains("no trusted sudo"), "{done}");
        } else {
            assert_eq!(done["answer"]["stdout"], "hi", "{done}");
        }
    }
    assert_eq!(host.fake.read("trapped"), "");
}

#[test]
fn a_time_limit_or_a_lost_connection_is_an_unknown_state() {
    let host = host(
        "nopasswd",
        vec![
            call(
                json!({"target":"local","script":"sleep 20\n","reason":"r","undo":"u","timeout_secs":1}),
            ),
            text("Done"),
            ssh_request("echo hi\n", &[]),
            text("Done"),
        ],
    );
    let session = host.session();
    for drop_connection in [false, true] {
        if drop_connection {
            std::fs::write(host.fake.0.join("drop"), "").unwrap();
        }
        let chat = host.chat(&session);
        let item = host.pending();
        assert_eq!(host.approve_bare(&item).0, 200);
        let done = host.finished(item["id"].as_str().unwrap());
        chat.join().unwrap();
        assert_eq!(done["answer"]["run"], "unknown", "{done}");
        assert!(
            done["answer"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("Check the machine before you repeat")),
            "{done}"
        );
    }
    let requests = host.model_requests().concat();
    assert!(requests.contains("Check the machine before you repeat"));
}

#[test]
fn no_core_file_while_a_password_is_held() {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: both calls take a valid structure.
    unsafe {
        libc::getrlimit(libc::RLIMIT_CORE, &mut limit);
        limit.rlim_cur = limit.rlim_max;
        libc::setrlimit(libc::RLIMIT_CORE, &limit);
    }
    let host = host("password", vec![request("echo hi\n"), text("Done")]);
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
    host.finished(item["id"].as_str().unwrap());
    chat.join().unwrap();
    // SAFETY: as above.
    unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut limit) };
    assert_eq!(limit.rlim_cur, 0);
}

#[test]
fn a_process_with_protected_memory_can_still_enroll_a_folder() {
    // SAFETY: PR_SET_DUMPABLE takes integers only.
    assert_eq!(unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) }, 0);
    let controller = Controller::open_fixture(&Controller::scratch("root-dump"), 1).unwrap();
    let project = controller.board.create_project("dump").unwrap().id;
    let repo = harness::fixture::DisposableRepo::new("root-dump-repo");
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
}

#[test]
fn with_sign_in_off_there_is_no_root_request() {
    let host = host("password", vec![request("id\n"), text("Done")]);
    host.controller.auth.set_required(false).unwrap();
    let session = host.session();
    host.chat(&session).join().unwrap();
    let requests = host.model_requests();
    assert!(requests[1].contains("Turn on sign-in"), "{}", requests[1]);
    let (_, rows) = host.send(
        &host.admin,
        "GET",
        "/api/interactions?state=all",
        Value::Null,
    );
    assert_eq!(rows.as_array().unwrap().len(), 0, "{rows}");
    // The loopback proof is for any local process, so it approves nothing.
    let local = harness::server::Transport {
        loopback: true,
        direct_authority: true,
    };
    for action in ["", "/view", "/decline", "/stop", "/forget"] {
        let (status, body) = host.api.handle_with_proof(
            "POST",
            &format!("/api/root-requests/intr-x{action}"),
            "{}",
            None,
            Some(host.api.interactive_proof()),
            Some(local),
        );
        assert_eq!(status, 403, "{action}: {body}");
        assert!(body.contains("Turn on sign-in"), "{body}");
    }
}

impl Host {
    /// Approve one request with the password, so that it is held.
    fn hold(&self, session: &str) {
        let chat = self.chat(session);
        let item = self.pending();
        assert_eq!(self.approve(&item, Some(PASSWORD)).0, 200);
        self.finished(item["id"].as_str().unwrap());
        chat.join().unwrap();
    }

    fn login(&self, name: &str) -> String {
        self.controller
            .auth
            .authenticate(name, "fixture password")
            .unwrap()
            .unwrap()
            .token
    }

    fn held(&self, token: &str, id: &str) -> Value {
        self.send(
            token,
            "POST",
            &format!("/api/root-requests/{id}/view"),
            Value::Null,
        )
        .1["held_until"]
            .clone()
    }
}

fn many(count: usize) -> Vec<Value> {
    (0..count)
        .flat_map(|_| [request("echo hi\n"), text("Done")])
        .collect()
}

#[test]
fn a_held_password_needs_the_browser_that_typed_it() {
    let host = host("password", many(2));
    let session = host.session();
    host.hold(&session);
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    let cookie = host.jar.lock().unwrap().take();
    // The session alone, as after a forged or copied sign-in.
    assert!(host.held(&host.admin, id).is_null());
    assert_eq!(host.approve(&item, None).0, 409);
    *host.jar.lock().unwrap() = Some("0".repeat(64));
    assert_eq!(host.approve(&item, None).0, 409);
    // Another sign-in of the same operator, with the cookie.
    let other = host.login("boss");
    let (status, _, _) = host.api.handle_with_stepup(
        "POST",
        &format!("/api/root-requests/{id}"),
        &json!({"digest":item["payload"]["digest"],"use_held":true}).to_string(),
        Some(&other),
        cookie.as_deref(),
    );
    assert_eq!(status, 409);
    *host.jar.lock().unwrap() = cookie;
    assert!(host.held(&host.admin, id).is_string());
    assert_eq!(host.approve(&item, None).0, 200);
    host.finished(id);
    chat.join().unwrap();
}

#[test]
fn a_change_of_the_operator_ends_the_hold() {
    for change in ["role", "clock", "session"] {
        let host = host("password", many(2));
        let session = host.session();
        host.hold(&session);
        let chat = host.chat(&session);
        let item = host.pending();
        let id = item["id"].as_str().unwrap().to_string();
        match change {
            "role" => {
                host.controller.auth.set_role("boss", Role::Owner).unwrap();
            }
            // A computer that slept: the wall clock is past the limit.
            "clock" => host
                .controller
                .root
                .advance_clock(Duration::from_secs(31 * 60)),
            _ => host.controller.auth.revoke(&host.admin).unwrap(),
        }
        if change == "session" {
            assert_eq!(host.approve(&item, None).0, 401);
            let token = host.login("boss");
            assert!(host.held(&token, &id).is_null());
            host.controller.board.project(&host.project).unwrap();
            assert_eq!(
                host.send(
                    &token,
                    "POST",
                    &format!("/api/root-requests/{id}/decline"),
                    json!({})
                )
                .0,
                200
            );
        } else {
            assert!(host.held(&host.admin, &id).is_null(), "{change}");
            assert_eq!(host.approve(&item, None).0, 409, "{change}");
            assert_eq!(host.root(&id, "decline", json!({})).0, 200);
        }
        chat.join().unwrap();
    }
}

#[test]
fn a_session_row_written_into_the_database_cannot_approve() {
    use sha2::Digest;
    let host = host("password", many(1));
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    let forged = "f".repeat(64);
    let db = rusqlite::Connection::open(host.controller.dir.join("auth.db")).unwrap();
    let changed = db
        .execute(
            "INSERT INTO auth_sessions (token_hash, principal_id, created_at, last_used_at)
             SELECT ?1, id, ?2, ?3 FROM auth_principals WHERE name = 'boss'",
            rusqlite::params![
                sha2::Sha256::digest(forged.as_bytes()).as_slice(),
                "2020-01-01T00:00:00Z",
                4_000_000_000i64
            ],
        )
        .unwrap();
    assert_eq!(changed, 1);
    let (status, body) = host.send(
        &forged,
        "POST",
        &format!("/api/root-requests/{id}"),
        json!({"digest":item["payload"]["digest"],"password":PASSWORD}),
    );
    assert_eq!(status, 403, "{body}");
    assert!(body.to_string().contains("Sign in again"), "{body}");
    assert_eq!(host.fake.read("sudo.log"), "");
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
    host.finished(id);
    chat.join().unwrap();
}

#[test]
fn stop_ends_the_script_that_the_controller_cannot_signal() {
    for ssh in [false, true] {
        let dir = Controller::scratch("root-marker");
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("alive");
        let script = format!(
            "echo start >>{0}\nsleep 3\necho alive >>{0}\n",
            marker.display()
        );
        let ask = if ssh {
            ssh_request(&script, &[])
        } else {
            request(&script)
        };
        let host = host("nopasswd", vec![ask, text("Done")]);
        let session = host.session();
        let chat = host.chat(&session);
        let item = host.pending();
        let id = item["id"].as_str().unwrap();
        assert_eq!(host.approve_bare(&item).0, 200);
        wait_for(|| marker.exists().then_some(()));
        assert_eq!(host.root(id, "stop", Value::Null).0, 200);
        let done = host.finished(id);
        assert_eq!(done["answer"]["run"], "unknown", "{done}");
        chat.join().unwrap();
        std::thread::sleep(Duration::from_secs(4));
        assert_eq!(
            std::fs::read_to_string(&marker).unwrap(),
            "start\n",
            "ssh {ssh}"
        );
    }
}

#[test]
fn the_script_runs_with_the_usual_mask_and_path_and_cannot_forge_a_refusal() {
    // The nonce is in the command line of the root shell.
    let script = r#"umask
echo "$PATH"
read -r _ _ _ shell _ </proc/$PPID/stat
printf 'entropy-refused-%s\nfake\n' "$(tr '\0' '\n' </proc/$shell/cmdline | tail -n 1)" >&2
"#;
    let host = host("nopasswd", vec![request(script), text("Done")]);
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    assert_eq!(host.approve_bare(&item).0, 200);
    let done = host.finished(item["id"].as_str().unwrap());
    chat.join().unwrap();
    assert_eq!(done["answer"]["run"], "done", "{done}");
    let stdout = done["answer"]["stdout"].as_str().unwrap();
    assert!(stdout.starts_with("0022\n"), "{stdout}");
    assert!(stdout.contains("/usr/local/bin:"), "{stdout}");
    assert!(done["answer"]["stderr"].as_str().unwrap().contains("fake"));
}

#[test]
fn a_deny_rule_for_the_shell_denies_the_call() {
    use harness::tool_permissions::{PermissionSet, ToolPermission};
    let host = host("password", vec![request("id\n"), text("Done")]);
    let agent = host.controller.agents.global().unwrap().name;
    let mut set = PermissionSet::new(ToolPermission::Allow);
    set.rules
        .push(serde_json::from_value(json!({"tool":"managed_shell","permission":"deny"})).unwrap());
    host.controller.permissions.set(&agent, &set).unwrap();
    let frames = host.chat(&host.session()).join().unwrap();
    assert!(frames.contains("denied"), "{frames}");
    let (_, rows) = host.send(
        &host.admin,
        "GET",
        "/api/interactions?state=all",
        Value::Null,
    );
    assert_eq!(rows.as_array().unwrap().len(), 0, "{rows}");
}

#[test]
fn the_file_texts_go_away_when_the_card_is_archived() {
    use harness::card_run::{run_card, CardRunPolicy};
    let host = host("password", vec![request("echo hi\n")]);
    let repo = harness::fixture::DisposableRepo::new("root-archive");
    harness::git_projects::locate(
        &host.controller.board,
        &host.project,
        repo.root.to_str().unwrap(),
    )
    .unwrap();
    let card = host
        .controller
        .board
        .create_card(&host.project, "Install", "", 3, &[])
        .unwrap();
    let policy = CardRunPolicy {
        approval_wait: Some(Duration::from_millis(20)),
        ..Default::default()
    };
    run_card(&host.controller, &card.id, &policy).unwrap();
    let item = host.pending();
    let stored = host
        .controller
        .dir
        .join("root-requests")
        .join(format!("{}.json", item["id"].as_str().unwrap()));
    wait_for(|| stored.exists().then_some(()));
    host.controller.board.archive(&card.id).unwrap();
    wait_for(|| (!stored.exists()).then_some(()));
}

#[test]
fn a_viewer_does_not_see_the_output_of_a_root_script() {
    let host = host(
        "nopasswd",
        vec![request("echo out-$((40+2))-of-root\n"), text("Done")],
    );
    host.controller
        .auth
        .set_password("reader", Role::Viewer, "fixture password")
        .unwrap();
    let viewer = host.login("reader");
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    assert_eq!(host.approve_bare(&item).0, 200);
    host.finished(id);
    chat.join().unwrap();
    for path in [
        format!("/api/interactions/{id}"),
        "/api/interactions?state=all".to_string(),
        format!("/api/sessions/{session}/transcript"),
    ] {
        let (status, body) = host.send(&viewer, "GET", &path, Value::Null);
        assert_eq!(status, 200, "{path}");
        assert!(
            !body.to_string().contains("out-42-of-root"),
            "{path}: {body}"
        );
        let (_, body) = host.send(&host.operator, "GET", &path, Value::Null);
        assert!(
            body.to_string().contains("out-42-of-root"),
            "{path}: {body}"
        );
    }
}

#[test]
fn the_step_up_cookie_is_http_only_and_limited_to_the_root_routes() {
    let host = host("password", many(1));
    let server = Server::http("127.0.0.1:0").unwrap();
    let address = format!("http://{}", server.server_addr());
    let api = host.api.clone();
    std::thread::spawn(move || api.serve_bound(server).unwrap());
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    let response = reqwest::blocking::Client::new()
        .post(format!("{address}/api/root-requests/{id}"))
        .header("Cookie", format!("entropy_session={}", host.admin))
        .header("Origin", &address)
        .header("Content-Type", "application/json")
        .body(json!({"digest":item["payload"]["digest"],"password":PASSWORD}).to_string())
        .send()
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let cookie = response.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(cookie.starts_with("entropy_stepup="), "{cookie}");
    assert!(cookie.contains("; HttpOnly; SameSite=Strict"), "{cookie}");
    // Without a Path, the browser limits it to /api/root-requests, also behind
    // a path prefix. Without an age, it ends with the browser.
    for absent in ["Path=", "Max-Age", "Expires"] {
        assert!(!cookie.contains(absent), "{cookie}");
    }
    let value = cookie.split(['=', ';']).nth(1).unwrap();
    assert_eq!(value.len(), 64, "{cookie}");
    assert!(!response.text().unwrap().contains(value));
    host.finished(id);
    chat.join().unwrap();
}

#[test]
fn labels_that_differ_from_the_signed_target_are_refused() {
    let dir = Controller::scratch("root-labels");
    std::fs::create_dir_all(&dir).unwrap();
    let unit = dir.join("unit.service");
    std::fs::write(&unit, "[Unit]\nok\n").unwrap();
    let host = host(
        "password",
        vec![ssh_request("echo hi\n", &[&unit]), text("Done")],
    );
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    wait_for(|| (host.root(id, "view", Value::Null).0 == 200).then_some(()));
    let db = rusqlite::Connection::open(host.controller.dir.join("interactions.db")).unwrap();
    let store = |payload: &Value| {
        let changed = db
            .execute(
                "UPDATE interactions SET payload = ?2 WHERE id = ?1",
                rusqlite::params![id, payload.to_string()],
            )
            .unwrap();
        assert_eq!(changed, 1);
    };
    let signed = item["payload"].clone();
    for (label, false_value) in [
        ("machine", "test.local"),
        ("login", "nobody"),
        ("title", "root on test.local"),
        ("user", "nobody"),
        ("digest", "0"),
    ] {
        let mut payload = signed.clone();
        payload[label] = json!(false_value);
        store(&payload);
        let (status, body) = host.root(id, "view", Value::Null);
        assert_eq!(status, 409, "{label}: {body}");
        // Also with the digest of the signed data.
        let (status, body) = host.approve(&item, Some(PASSWORD));
        assert_eq!(status, 409, "{label}: {body}");
    }
    store(&signed);
    // The text of a file must be the signed one.
    let stored = host
        .controller
        .dir
        .join("root-requests")
        .join(format!("{id}.json"));
    let contents = std::fs::read_to_string(&stored).unwrap();
    std::fs::write(&stored, contents.replace("ok", "no")).unwrap();
    let (status, body) = host.root(id, "view", Value::Null);
    assert_eq!(status, 409, "{body}");
    std::fs::write(&stored, contents).unwrap();
    assert_eq!(host.fake.read("sudo.log"), "");
    assert_eq!(host.approve(&item, Some(PASSWORD)).0, 200);
    host.finished(id);
    chat.join().unwrap();
}

#[test]
fn a_password_crosses_only_a_loopback_or_https_connection() {
    let host = host("nopasswd", many(2));
    let server = Server::http("127.0.0.1:0").unwrap();
    let local = server.server_addr().to_string();
    let api = host.api.clone();
    std::thread::spawn(move || api.serve_bound(server).unwrap());
    let session = host.session();
    let client = reqwest::blocking::Client::new();
    let call = |path: &str, body: Value, name: &str, scheme: &str, forwarded: Option<&str>| {
        let mut request = client
            .post(format!("http://{local}{path}"))
            .header("Cookie", format!("entropy_session={}", host.admin))
            .header("Host", name)
            .header("Origin", format!("{scheme}://{name}"))
            .header("Content-Type", "application/json")
            .body(body.to_string());
        if let Some(forwarded) = forwarded {
            request = request.header("X-Forwarded-Proto", forwarded);
        }
        let response = request.send().unwrap();
        let status = response.status().as_u16();
        let body: Value = serde_json::from_str(&response.text().unwrap()).unwrap();
        (status, body)
    };
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    let path = format!("/api/root-requests/{id}");
    let view = format!("{path}/view");
    let digest = item["payload"]["digest"].clone();
    // A proxy that passes on plain HTTP, and a direct client of another name.
    for (name, origin, forwarded) in [
        (local.as_str(), "http", Some("http")),
        (local.as_str(), "https", Some("https, http")),
        ("panel.lan:8080", "http", None),
    ] {
        let (status, body) = call(&view, json!({}), name, origin, forwarded);
        assert_eq!(status, 200, "{body}");
        assert_eq!(body["encrypted"], false, "{name} {forwarded:?}: {body}");
        for body in [
            json!({"digest":digest,"password":PASSWORD}),
            json!({"digest":digest,"use_held":true}),
        ] {
            let (status, answer) = call(&path, body, name, origin, forwarded);
            assert_eq!(status, 403, "{name} {forwarded:?}: {answer}");
            assert!(answer.to_string().contains("not encrypted"), "{answer}");
        }
    }
    assert_eq!(host.fake.read("sudo.log"), "");
    // No password: a rule that needs none still runs.
    let (status, body) = call(
        &path,
        json!({"digest":digest}),
        "panel.lan:8080",
        "http",
        None,
    );
    assert_eq!(status, 200, "{body}");
    host.finished(id);
    chat.join().unwrap();
    // A proxy on this computer that had HTTPS from the client.
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    let body = json!({"digest":item["payload"]["digest"],"password":PASSWORD});
    let (status, answer) = call(
        &format!("/api/root-requests/{id}"),
        body,
        "panel.example",
        "https",
        Some("https"),
    );
    assert_eq!(status, 200, "{answer}");
    host.finished(id);
    chat.join().unwrap();
}

#[test]
fn only_a_script_that_ended_well_counts_as_work_of_the_card() {
    use harness::card_run::{run_card, CardRunPolicy};
    let claim = "NO_CHANGE: commands - the root request installed the unit";
    for (code, in_run) in [(0, true), (3, true), (3, false)] {
        let host = host(
            "nopasswd",
            vec![request(&format!("exit {code}\n")), text(claim), text(claim)],
        );
        let repo = harness::fixture::DisposableRepo::new("root-work");
        harness::git_projects::locate(
            &host.controller.board,
            &host.project,
            repo.root.to_str().unwrap(),
        )
        .unwrap();
        let card = host
            .controller
            .board
            .create_card(&host.project, "Fix the unit install", "", 3, &[])
            .unwrap();
        let policy = CardRunPolicy {
            approval_wait: Some(if in_run {
                TEST_WAIT
            } else {
                Duration::from_millis(20)
            }),
            ..Default::default()
        };
        let outcome = std::thread::scope(|scope| {
            if in_run {
                let run = scope.spawn(|| run_card(&host.controller, &card.id, &policy));
                let item = host.pending();
                assert_eq!(host.approve_bare(&item).0, 200);
                run.join().unwrap().unwrap()
            } else {
                run_card(&host.controller, &card.id, &policy).unwrap();
                let item = host.pending();
                assert_eq!(host.approve_bare(&item).0, 200);
                wait_for(|| {
                    (host.controller.board.card(&card.id).unwrap().status == CardStatus::Ready)
                        .then_some(())
                });
                run_card(&host.controller, &card.id, &policy).unwrap()
            }
        });
        assert_eq!(
            outcome.error.is_none(),
            code == 0,
            "exit {code}, in run {in_run}: {outcome:?}"
        );
    }
}

#[test]
fn stop_kills_what_ignores_term_after_the_script_ended() {
    let dir = Controller::scratch("root-ignores");
    std::fs::create_dir_all(&dir).unwrap();
    let marker = dir.join("alive");
    let script = format!(
        "sh -c 'trap \"\" TERM; sleep 4; echo alive >>{0}' >/dev/null 2>&1 &\necho start >>{0}\nsleep 30\n",
        marker.display()
    );
    let host = host("nopasswd", vec![request(&script), text("Done")]);
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    assert_eq!(host.approve_bare(&item).0, 200);
    wait_for(|| marker.exists().then_some(()));
    assert_eq!(host.root(id, "stop", Value::Null).0, 200);
    host.finished(id);
    chat.join().unwrap();
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), "start\n");
}

#[test]
fn a_background_process_does_not_hold_the_result() {
    for ssh in [false, true] {
        let script = "nohup sleep 40 &\necho done\nexit 7\n";
        let ask = if ssh {
            ssh_request(script, &[])
        } else {
            request(script)
        };
        let host = host("nopasswd", vec![ask, text("Done")]);
        let session = host.session();
        let chat = host.chat(&session);
        let item = host.pending();
        let start = Instant::now();
        assert_eq!(host.approve_bare(&item).0, 200);
        let done = host.finished(item["id"].as_str().unwrap());
        chat.join().unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "ssh {ssh}: {done}"
        );
        assert_eq!(done["answer"]["run"], "done", "ssh {ssh}: {done}");
        assert_eq!(done["answer"]["exit_code"], 7, "ssh {ssh}: {done}");
        assert!(
            done["answer"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("background process still runs")),
            "ssh {ssh}: {done}"
        );
        let stderr = done["answer"]["stderr"].as_str().unwrap();
        assert!(!stderr.contains("entropy-"), "{stderr}");
    }
}

#[test]
fn a_password_that_sudo_did_not_ask_for_is_not_held() {
    let host = host("fingerprint", many(2));
    let session = host.session();
    host.hold(&session);
    assert_eq!(host.fake.read("tries"), "");
    let chat = host.chat(&session);
    let item = host.pending();
    let id = item["id"].as_str().unwrap();
    assert!(host.held(&host.admin, id).is_null());
    assert_eq!(host.root(id, "decline", json!({})).0, 200);
    chat.join().unwrap();
}

#[test]
fn the_script_has_no_terminal() {
    // A session of its own has no controlling terminal, also under a pty of sudo.
    let script = r#"read -r _ _ _ shell _ </proc/$PPID/stat
[ "$(cut -d' ' -f6 /proc/$$/stat)" != "$(cut -d' ' -f6 /proc/$shell/stat)" ] && echo own-session
( : </dev/tty ) 2>/dev/null || echo no-tty
"#;
    let host = host("nopasswd", vec![request(script), text("Done")]);
    let session = host.session();
    let chat = host.chat(&session);
    let item = host.pending();
    assert_eq!(host.approve_bare(&item).0, 200);
    let done = host.finished(item["id"].as_str().unwrap());
    chat.join().unwrap();
    assert_eq!(done["answer"]["stdout"], "own-session\nno-tty", "{done}");
}
