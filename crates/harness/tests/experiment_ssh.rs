//! Manual integration check against a disposable, loopback-only SSH daemon.
#![cfg(target_os = "linux")]

use harness::{controller::Controller, experiments::fleet::artifacts, server::Api};
use serde_json::{json, Value};
use std::{
    fs,
    net::{TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command},
    sync::Arc,
    time::Duration,
};

struct Daemon(Child);
impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct State(std::path::PathBuf);
impl Drop for State {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_script(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
#[ignore = "requires OpenSSH server, client, keyscan and keygen on a local Linux host"]
fn pinned_loopback_ssh_transfers_evidence() {
    let dir = Controller::scratch("experiment-ssh");
    fs::create_dir(&dir).unwrap();
    let _state = State(dir.clone());
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let c = Arc::new(Controller::open_fixture(&dir, 1).unwrap());
    let session = c
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    c.auth.set_required(true).unwrap();
    let project = c.board.create_project("Loopback").unwrap();
    let card = c
        .board
        .create_card(&project.id, "Loopback", "", 0, &[])
        .unwrap();
    let api = Api::new(c.clone());
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let user = std::env::var("USER").unwrap();
    let path = dir.display();
    let host_key = dir.join("server");
    let client = dir.join("ssh-keys/client");
    for key in [&host_key, &client] {
        assert!(Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(key)
            .status()
            .unwrap()
            .success());
    }
    fs::write(
        dir.join("authorized"),
        format!(
            "restrict,from=\"127.0.0.1\" {}",
            fs::read_to_string(client.with_extension("pub")).unwrap()
        ),
    )
    .unwrap();
    write_script(
        &dir.join("resource-queue"),
        r#"#!/bin/sh
case "$1" in
acquire|wait) echo '{"status":"granted","ticket":{"id":"loopback","state":"granted"}}';;
release|cancel) exit 0;;
*) exit 2;;
esac
"#,
    );
    let config = dir.join("sshd_config");
    fs::write(
        &config,
        format!(
            "ListenAddress 127.0.0.1
Port {port}
HostKey {path}/server
PidFile {path}/sshd.pid
AuthorizedKeysFile {path}/authorized
AllowUsers {user}
AuthenticationMethods publickey
PasswordAuthentication no
UsePAM no
DisableForwarding yes
PermitTTY no
SetEnv PATH={path}:/usr/bin:/bin XDG_CONFIG_HOME={path}
"
        ),
    )
    .unwrap();
    let _server = Daemon(
        Command::new("/usr/bin/sshd")
            .args(["-D", "-e", "-f"])
            .arg(config)
            .spawn()
            .unwrap(),
    );
    for _ in 0..3000 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let post = |route: &str, req: Value| {
        let (status, text) =
            api.handle_with_auth("POST", route, &req.to_string(), Some(&session.token));
        assert!((200..300).contains(&status), "{route}: {text}");
        serde_json::from_str::<Value>(&text).unwrap()
    };
    let host = post(
        "/api/hosts",
        json!({"name":"loopback","project_id":project.id,"address":"127.0.0.1","port":port,"user":user,"key_ref":"client"}),
    );
    let id = host["id"].as_str().unwrap();
    let scanned = post(&format!("/api/hosts/{id}/scan-key"), json!({}));
    let key = Command::new("ssh-keygen")
        .args(["-lf"])
        .arg(host_key.with_extension("pub"))
        .output()
        .unwrap();
    let expected = String::from_utf8(key.stdout).unwrap();
    assert_eq!(
        scanned["candidate_fingerprint"],
        expected.split_whitespace().nth(1).unwrap()
    );
    post(
        &format!("/api/hosts/{id}/confirm-key"),
        json!({"fingerprint":scanned["candidate_fingerprint"]}),
    );
    let name = format!("loopback-{}", uuid::Uuid::new_v4());
    // The worker host is this machine: keep its directory inside the fixture.
    let scratch = dir.join("remote");
    // The worker root has mode 0700.
    std::os::unix::fs::DirBuilderExt::mode(&mut fs::DirBuilder::new(), 0o700)
        .recursive(true)
        .create(scratch.join("verifiers"))
        .unwrap();
    let script = scratch.join("verifiers").join(&name);
    let source =
        "#!/bin/sh\nset -eu\necho '{\"valid\":true,\"session_pass\":false}' > \"$2/report.json\"\n";
    write_script(&script, source);
    let worker = env!("CARGO_BIN_EXE_entropy-experiment-worker");
    // Outside the PATH of the remote session: only the fleet setting names it.
    let queue = dir.join("fleet").join("lease-queue");
    let asked = dir.join("lease-queue-was-asked");
    fs::create_dir_all(queue.parent().unwrap()).unwrap();
    write_script(
        &queue,
        &format!(
            r#"#!/bin/sh
: > {}
case "$1" in
acquire|wait) echo '{{"status":"granted","ticket":{{"id":"fleet","state":"granted"}}}}';;
esac
exit 0
"#,
            asked.display()
        ),
    );
    c.experiment_fleet(
        &session.token,
        json!({"op":"configure","settings":{"worker_binary":worker,"queue_bin":queue}}),
    )
    .unwrap();
    c.experiment_fleet(&session.token,json!({"op":"register","project":project.id,"worker":{
        "id":name,"kind":"ssh","host":id,"scratch":scratch,"verifiers":{(name.clone()):artifacts::sha256_hex(source.as_bytes())}
    }})).unwrap();
    let run = |body| post(&format!("/api/projects/{}/experiments", project.id), body);
    run(json!({"op":"enable","enabled":true}));
    run(json!({"op":"create","card":card.id,"hypothesis":"Loopback measurement"}));
    let variant = run(
        json!({"op":"variant","card":card.id,"name":"one","patch":"--- a/x\n+++ b/x\n@@ -1 +1 @@\n-a\n+b\n"}),
    );
    run(
        json!({"op":"approve","card":card.id,"contract":{"worker":name,"workload":"fixture","baseline":"b".repeat(40),
        "verifier":name,"gpu_seconds":10,"edit_paths":["x"],"max_gpu_seconds":10,"max_attempts":1,
        "deadline":chrono::Utc::now().timestamp()+300,"tools":["measure"],"model":"fixture","model_budget_micros":1}}),
    );
    let result = run(
        json!({"op":"run","card":card.id,"variant":"one","revision":variant["revision"],"key":"ssh"}),
    );
    assert_eq!(result["valid"], true);
    assert_eq!(result["worker_kind"], "ssh");
    assert!(asked.exists(), "the fleet queue was not used");
    fs::remove_file(script).unwrap();
    fs::remove_dir_all(scratch.join(result["attempt_id"].as_str().unwrap())).unwrap();
    drop(_server);
}
