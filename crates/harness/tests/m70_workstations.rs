#![cfg(target_os = "linux")]
#[path = "support/workstation.rs"]
mod fixture;

fn overlay_available(f: &fixture::TerminalFixture) -> bool {
    let probe = f.shell("true");
    assert!(probe.starts_with("exit 0 "), "{probe}");
    let api = harness::server::Api::new(f.controller.clone());
    let project = f.ctx.services.project.as_deref().unwrap();
    let (status, body) = api.handle("GET", &format!("/api/workstations?project={project}"), "");
    assert_eq!(status, 200, "{body}");
    let rows: serde_json::Value = serde_json::from_str(&body).unwrap();
    let available = rows["workstations"][0]["overlay_available"]
        .as_bool()
        .expect("workstation overlay capability is reported");
    assert_eq!(
        probe.contains("workstation overlay unavailable; home only"),
        !available,
        "{probe}"
    );
    available
}

fn report_overlay_not_run(test: &str) {
    use std::io::Write;
    // Write directly to stderr so libtest does not hide this result.
    writeln!(
        std::io::stderr().lock(),
        "{test}: not_run (needs bubblewrap >= 0.11 with unprivileged overlay support)"
    )
    .unwrap();
}

#[test]
fn workstations_are_visible_to_the_operator() {
    let f = fixture::TerminalFixture::new();
    let _ = f.shell("printf '%s\\n' \"$HOME\"");
    let api = harness::server::Api::new(f.controller.clone());
    let project = f.ctx.services.project.as_deref().unwrap();
    let (status, body) = api.handle("GET", &format!("/api/workstations?project={project}"), "");
    assert_eq!(status, 200, "{body}");
    let body: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(body["workstations"][0]["agent"], "worker", "{body}");
}

#[test]
fn workstation_home_and_installs_persist_only_for_the_same_agent() {
    let mut f = fixture::TerminalFixture::new();
    let overlay = overlay_available(&f);
    let state_canary = f.controller.dir.join("must-stay-hidden");
    std::fs::write(&state_canary, "controller canary").unwrap();
    let install = format!("/usr/local/bin/m70-{}", uuid::Uuid::new_v4());
    let install_command = if overlay {
        format!("printf 'install' > {install}")
    } else {
        report_overlay_not_run(
            "workstation_home_and_installs_persist_only_for_the_same_agent: system install",
        );
        "test ! -w /usr/local/bin".to_string()
    };
    let command = format!(
        "test ! -e '{}' && printf 'home' > \"$HOME/example\" && {install_command}",
        state_canary.display()
    );
    let output = f.shell(&command);
    assert!(output.starts_with("exit 0 "), "{output}");
    assert!(!std::path::Path::new(&install).exists());
    f.ctx.card_id = "second-session".into();
    let extra = if overlay { install.as_str() } else { "" };
    let output = f.shell(&format!("cat \"$HOME/example\" {extra}"));
    let expected = if overlay { "homeinstall" } else { "home" };
    assert!(output.contains(&format!("\n{expected}\n")), "{output}");
    f.ctx.owner = "another-worker".into();
    let output = f.shell(&format!(
        "test ! -e \"$HOME/example\" && test ! -e {install}"
    ));
    assert!(output.starts_with("exit 0 "), "{output}");
}

#[test]
fn deleting_a_lower_file_persists_a_private_whiteout() {
    let mut f = fixture::TerminalFixture::new();
    if !overlay_available(&f) {
        report_overlay_not_run("deleting_a_lower_file_persists_a_private_whiteout");
        return;
    }
    let name = std::fs::read_dir("/usr/local/bin")
        .unwrap()
        .flatten()
        .find(|entry| {
            entry.file_type().is_ok_and(|kind| kind.is_file())
                && entry
                    .file_name()
                    .as_encoded_bytes()
                    .iter()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(byte))
        })
        .expect("an ordinary file in /usr/local/bin");
    let lower = name.path();
    let removed = f.shell(&format!(
        "rm -- {}; test ! -e {}",
        lower.display(),
        lower.display()
    ));
    assert!(removed.starts_with("exit 0 "), "{removed}");
    assert!(lower.is_file());
    f.ctx.card_id = "next-session".into();
    let next = f.shell(&format!("test ! -e {}", lower.display()));
    assert!(next.starts_with("exit 0 "), "{next}");
}

#[test]
fn quota_reset_snapshot_prune_and_api_roles() {
    use harness::auth::Role;
    use serde_json::{json, Value};
    let f = fixture::TerminalFixture::new();
    let overlay = overlay_available(&f);
    let (install, part) = if overlay {
        ("/opt/workstation-item", "overlay")
    } else {
        report_overlay_not_run("quota_reset_snapshot_prune_and_api_roles: overlay reset");
        ("\"$HOME/workstation-item\"", "home")
    };
    let api = harness::server::Api::new(f.controller.clone());
    let project = f.ctx.services.project.as_deref().unwrap();
    let route = format!("/api/workstations/{project}/worker");
    let configured = api.handle(
        "PATCH",
        &format!("/api/projects/{project}/settings"),
        r#"{"workstation":{"quota_bytes":65536}}"#,
    );
    assert_eq!(configured.0, 200, "{configured:?}");
    let result = f.shell(&format!("mkdir -p \"$HOME/.cache/pip\"; truncate -s 90000 \"$HOME/.cache/pip/item\"; echo install > {install}"));
    assert!(result.contains("quota exceeded"), "{result}");
    assert!(f
        .call(
            "managed_shell",
            json!({"command":"touch \"$HOME/refused\""})
        )
        .unwrap_err()
        .contains("quota exceeded"));
    assert_eq!(api.handle("POST", &format!("{route}/prune"), "{}").0, 200);
    let result = f.shell(&format!(
        "test ! -e \"$HOME/refused\" && echo install > {install}"
    ));
    assert!(result.starts_with("exit 0 "), "{result}");
    let auth = &f.controller.auth;
    auth.set_password("owner", Role::Owner, "test-password")
        .unwrap();
    auth.set_password("viewer", Role::Viewer, "test-password")
        .unwrap();
    auth.set_password("operator", Role::Operator, "test-password")
        .unwrap();
    auth.set_password("admin", Role::Admin, "test-password")
        .unwrap();
    auth.set_required(true).unwrap();
    let login = |name| {
        auth.authenticate(name, "test-password")
            .unwrap()
            .unwrap()
            .token
    };
    let admin = login("admin");
    let viewer = login("viewer");
    let operator = login("operator");
    assert_eq!(
        api.handle_with_auth(
            "GET",
            &format!("/api/workstations?project={project}"),
            "",
            Some(&viewer)
        )
        .0,
        200
    );
    assert_eq!(
        api.handle_with_auth("POST", &format!("{route}/snapshot"), "", Some(&operator))
            .0,
        403
    );
    assert_eq!(
        api.handle_with_auth(
            "POST",
            &format!("{route}/reset"),
            &json!({"part":part}).to_string(),
            Some(&viewer)
        )
        .0,
        403
    );
    let (status, body) =
        api.handle_with_auth("POST", &format!("{route}/snapshot"), "", Some(&admin));
    assert_eq!(status, 200, "{body}");
    let body: Value = serde_json::from_str(&body).unwrap();
    let id = body["id"].as_str().unwrap();
    assert!(f
        .controller
        .dir
        .join("workstation-snapshots")
        .join(format!("{id}.tar"))
        .is_file());
    assert_eq!(
        api.handle_with_auth(
            "POST",
            &format!("{route}/reset"),
            &json!({"part":part}).to_string(),
            Some(&admin)
        )
        .0,
        200
    );
    let output = f.shell(&format!("test ! -e {install}"));
    assert!(output.starts_with("exit 0 "), "{output}");
}

#[test]
fn fallback_keeps_home_without_writable_system_installs() {
    const FLAG: &str = "ENTROPY_TEST_M70_FALLBACK";
    if std::env::var_os(FLAG).is_none() {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "fallback_keeps_home_without_writable_system_installs",
                "--nocapture",
            ])
            .env(FLAG, "1")
            .env("ENTROPY_DISABLE_WORKSTATION_OVERLAY", "1")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let f = fixture::TerminalFixture::new();
    let output = f.shell("echo persists > \"$HOME/item\"; test ! -w /usr/local/bin");
    assert!(output.starts_with("exit 0 "), "{output}");
    assert!(
        output.contains("workstation overlay unavailable"),
        "{output}"
    );
    assert!(f.shell("cat \"$HOME/item\"").contains("\npersists\n"));
}

#[test]
fn card_initial_request_contains_workstation_brief_and_restarts_terminal_profile() {
    use harness::card_run::{run_card, CardRunPolicy};
    let f = fixture::TerminalFixture::new();
    let project = f.ctx.services.project.as_deref().unwrap();
    f.repo
        .write(".entropy/terminal.sh", "export PROFILE_MARK=first\n");
    harness::git_projects::locate(&f.controller.board, project, f.repo.root.to_str().unwrap())
        .unwrap();
    let card = f
        .controller
        .board
        .create_card(
            project,
            "Run workstation fixture",
            "Read the profile",
            1,
            &[],
        )
        .unwrap();
    let seen = fixture::provider(
        &f,
        vec![
            fixture::shell_reply("echo \"$PROFILE_MARK\"; export PROFILE_MARK=second"),
            fixture::answer(),
        ],
    );
    let result = run_card(&f.controller, &card.id, &CardRunPolicy::default()).unwrap();
    let captured = seen.lock().unwrap();
    assert_eq!(captured.len(), 2, "{result:?}");
    let system = captured[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "system")
        .unwrap()["content"]
        .as_str()
        .unwrap();
    assert!(
        system.contains("Terminal brief") && system.contains("Inbox: 0"),
        "{system}"
    );
    assert!(captured[1].to_string().contains("first"), "{captured:?}");
}

#[test]
fn parallel_card_runs_merge_disjoint_installs_and_preserve_the_first_conflicting_change() {
    use harness::agent::{
        AgentError, InferenceRoute, InferenceRouter, ModelAdapter, ModelMessage, ModelResponse,
        ToolCall,
    };
    use harness::card_run::{run_card, CardRunPolicy};
    use serde_json::{json, Value};
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex,
    };

    struct Install {
        gate: Arc<(Mutex<u8>, Condvar)>,
        first: AtomicBool,
        unique: &'static str,
    }

    impl ModelAdapter for Install {
        fn route(&self) -> InferenceRoute {
            InferenceRoute::Scripted
        }
        fn infer(&self, _: &[ModelMessage]) -> Result<ModelResponse, AgentError> {
            if self.first.swap(false, Ordering::SeqCst) {
                let (count, signal) = &*self.gate;
                let mut arrivals = count.lock().unwrap();
                *arrivals += 1;
                signal.notify_all();
                let (_arrivals, result) = signal
                    .wait_timeout_while(arrivals, std::time::Duration::from_secs(10), |n| *n < 2)
                    .unwrap();
                assert!(
                    !result.timed_out(),
                    "both card runs must reach their first request"
                );
                Ok(ModelResponse::ToolCalls(vec![ToolCall {
                    id: self.unique.into(),
                    name: "managed_shell".into(),
                    arguments: json!({"command":format!("echo {0} > /opt/shared; echo {0} > /opt/{0}", self.unique)}),
                }]))
            } else {
                Ok(ModelResponse::Text("Done".into()))
            }
        }
    }

    let f = fixture::TerminalFixture::with_capacity(2);
    if !overlay_available(&f) {
        report_overlay_not_run(
            "parallel_card_runs_merge_disjoint_installs_and_preserve_the_first_conflicting_change",
        );
        return;
    }
    let project = f.ctx.services.project.as_deref().unwrap();
    harness::git_projects::locate(&f.controller.board, project, f.repo.root.to_str().unwrap())
        .unwrap();
    let api = harness::server::Api::new(f.controller.clone());
    let cards: Vec<_> = ["first", "second"]
        .into_iter()
        .map(|name| {
            let card = f
                .controller
                .board
                .create_card(project, name, "", 1, &[])
                .unwrap();
            let result = api.handle(
                "PUT",
                &format!("/api/cards/{}/execution", card.id),
                r#"{"worktree":true}"#,
            );
            assert_eq!(result.0, 200, "{result:?}");
            (card.id, name)
        })
        .collect();
    let gate = Arc::new((Mutex::new(0), Condvar::new()));
    std::thread::scope(|scope| {
        let mut threads = Vec::new();
        for (index, (id, unique)) in cards.into_iter().enumerate() {
            if index == 1 {
                // Avoid two dispatchers competing to reserve the same ready
                // cards: start the second once the first owns its Run.
                let (count, signal) = &*gate;
                let got_first = signal
                    .wait_timeout_while(
                        count.lock().unwrap(),
                        std::time::Duration::from_secs(10),
                        |n| *n == 0,
                    )
                    .unwrap();
                assert!(
                    !got_first.1.timed_out(),
                    "the first run did not reach its model"
                );
            }
            let gate = gate.clone();
            let controller = f.controller.clone();
            threads.push(scope.spawn(move || {
                let policy = CardRunPolicy {
                    router_builder: Some(Box::new(move || {
                        InferenceRouter::new(vec![Box::new(Install {
                            gate: gate.clone(),
                            first: AtomicBool::new(true),
                            unique,
                        })])
                    })),
                    ..Default::default()
                };
                run_card(&controller, &id, &policy)
            }));
        }
        for thread in threads {
            let result = thread.join().unwrap().unwrap();
            assert_eq!(result.steps, 1, "{result:?}");
        }
    });
    let out = f.shell("test -e /opt/first && test -e /opt/second && cat /opt/shared");
    assert!(
        out.starts_with("exit 0 ") && (out.contains("\nfirst\n") || out.contains("\nsecond\n")),
        "{out}"
    );
    let (_, body) = api.handle("GET", &format!("/api/workstations?project={project}"), "");
    let rows: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        rows["workstations"][0]["conflicts"],
        json!(["opt/shared"]),
        "{rows}"
    );
}
