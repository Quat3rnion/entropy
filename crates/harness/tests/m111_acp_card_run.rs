//! Explicit ACP targets on user-started card runs: the target replaces the
//! hosted model loop with one turn of a registered external agent, inside the
//! existing attempt, policy and handoff lifecycle. Attribution fails closed on
//! unsafe or unrepresentable changes. Scripted fixtures only: the agent is a
//! local python process speaking ACP over stdio; no network.

use harness::acp_client::card::AcpCardTarget;
use harness::acp_client::AcpAgentRecord;
use harness::board::CardStatus;
use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use serde_json::json;
use std::sync::Arc;

/// The scripted agent: writes one file into the checkout and ends the turn.
/// `@SCENARIO@` is replaced per record so parallel tests never share state.
const AGENT_SCRIPT: &str = r#"
import json,sys,pathlib
SCENARIO = "@SCENARIO@"
selector = dict(id='model',name='Model',category='model',type='select',currentValue='default',options=[dict(value='default',name='Default'),dict(value='chosen',name='Chosen')])
def reply(i,x): print(json.dumps(dict(jsonrpc='2.0',id=i,result=x)),flush=True)
for line in sys.stdin:
 try: m=json.loads(line)
 except Exception: continue
 method=m.get('method',''); i=m.get('id')
 if method=='initialize': reply(i,{'protocolVersion':1,'agentCapabilities':{'loadSession':False}})
 elif method=='session/new': reply(i,{'sessionId':'remote-card-1','configOptions':[selector]})
 elif method=='session/set_config_option':
  assert m['params']['configId']=='model' and m['params']['value']=='chosen'
  if SCENARIO!='reject': selector['currentValue']='chosen'
  reply(i,{'configOptions':[selector]})
 elif method=='session/prompt':
  if SCENARIO in ('model','reject'): pathlib.Path('prompt-model.txt').write_text(selector['currentValue'])
  if SCENARIO=='slow':
   import time; time.sleep(4)
  try:
   pathlib.Path('agent-made.txt').write_text('created by the scripted card agent\n')
   if SCENARIO=='symlink': pathlib.Path('escaped').symlink_to('/etc/hostname')
   elif SCENARIO=='delete': pathlib.Path('app.rs').unlink()
   elif SCENARIO=='modify-tracked': pathlib.Path('app.rs').write_text('pub fn add(a: i32, b: i32) -> i32 { 99 }\n')
   elif SCENARIO=='restore-dirty': pathlib.Path('config.rs').write_text('pub const MODE: &str = "base";\n')
   elif SCENARIO=='nested':
    d=pathlib.Path('newdir/deep'); d.mkdir(parents=True)
    (d/'file.txt').write_text('nested new file\n')
   elif SCENARIO=='binary': pathlib.Path('bin.dat').write_bytes(bytes([0xff,0xfe,0x00,0x01]))
   elif SCENARIO=='oversize': pathlib.Path('big.txt').write_text('a' * (9 * 1024 * 1024))
   elif SCENARIO=='git-fail':
    import os; os.chmod('.', 0o400)
  except BaseException:
   import traceback; pathlib.Path('agent-error.log').write_text(traceback.format_exc())
  reply(i,{'stopReason':'max_tokens' if SCENARIO=='cut' else 'end_turn'})
 elif method=='session/cancel': reply(i,{'stopReason':'cancelled'})
"#;

struct Fixture {
    state: std::path::PathBuf,
    controller: Arc<Controller>,
    project: String,
    repo: DisposableRepo,
    agent: String,
}

fn fixture(tag: &str, scenario: &str) -> Fixture {
    let state = Controller::scratch(&format!("m111-{tag}"));
    let controller = Arc::new(Controller::open_fixture(&state, 1).unwrap());
    let repo = DisposableRepo::new(&format!("m111-{tag}"));
    let project = controller.board.create_project("m111").unwrap().id;
    harness::git_projects::locate(&controller.board, &project, repo.root.to_str().unwrap())
        .unwrap();
    // Deterministic verification: the check command always passes.
    let mut settings = controller.board.project_settings(&project).unwrap();
    settings.verification_command = Some("true".into());
    controller
        .board
        .set_project_settings(&project, &settings)
        .unwrap();
    let agent = format!("m111-agent-{tag}");
    controller
        .acp_agents
        .put(&AcpAgentRecord {
            name: agent.clone(),
            command: "/usr/bin/python3".into(),
            args: vec![
                "-I".into(),
                "-c".into(),
                AGENT_SCRIPT.replace("@SCENARIO@", scenario).into(),
            ],
            env_names: Vec::new(),
        })
        .unwrap();
    Fixture {
        state,
        controller,
        project,
        repo,
        agent,
    }
}

fn card(fx: &Fixture, title: &str) -> String {
    let card = fx
        .controller
        .board
        .create_card(&fx.project, title, "do the work", 3, &[])
        .unwrap();
    card.id
}

fn target(fx: &Fixture, model_id: Option<&str>) -> AcpCardTarget {
    AcpCardTarget {
        agent: fx.agent.clone(),
        model_id: model_id.map(str::to_string),
    }
}

#[test]
fn acp_card_run_lands_on_review_with_attributed_changes() {
    let fx = fixture("happy", "happy");
    let card_id = card(&fx, "create the deliverable");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    assert_eq!(outcome.card_state, CardStatus::Review);
    // The turn's change is an attributed delta and lands in the candidate.
    let candidate = outcome.checks["candidate_revision"]
        .as_str()
        .unwrap_or_default();
    assert!(!candidate.is_empty(), "{outcome:?}");
    let shown = fx
        .repo
        .git(&["show", &format!("{candidate}:agent-made.txt")]);
    assert!(
        shown.status.success(),
        "the agent's file is in the verified candidate: {outcome:?}"
    );
    assert!(String::from_utf8_lossy(&shown.stdout).contains("scripted card agent"));
    // Preexisting dirty file the turn left untouched is not a card change:
    // the fixture repo carries an uncommitted maintainer edit in config.rs.
    let config = fx.repo.git(&["show", &format!("{candidate}:config.rs")]);
    assert!(config.status.success());
    let config_text = String::from_utf8_lossy(&config.stdout);
    assert!(
        !config_text.contains("maintainer"),
        "the untouched preexisting edit leaked into the candidate: {config_text}"
    );
    // The attempt closed; the card waits for review, not completion.
    let attempts = fx.controller.board.attempts(&card_id).unwrap();
    assert!(!attempts.is_empty());
    assert!(attempts.iter().all(|a| a.finished_at.is_some()));
    // The turn is attributed to the card's own session.
    let sessions = fx.controller.sessions.card_sessions(&card_id).unwrap();
    assert!(!sessions.is_empty(), "the run recorded no session");
    let id = sessions.first().unwrap();
    let session = fx.controller.sessions.get(id).unwrap().unwrap();
    assert_eq!(session.card_id.as_deref(), Some(card_id.as_str()));
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_attributes_a_clean_tracked_file_from_its_head_base() {
    let fx = fixture("modify-tracked", "modify-tracked");
    let card_id = card(&fx, "modify the tracked file");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    let candidate = outcome.checks["candidate_revision"]
        .as_str()
        .unwrap_or_default();
    let shown = fx.repo.git(&["show", &format!("{candidate}:app.rs")]);
    assert!(shown.status.success(), "{outcome:?}");
    assert!(
        String::from_utf8_lossy(&shown.stdout).contains("99"),
        "the agent's tracked edit is in the verified candidate"
    );
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_fails_closed_on_a_symlink_escape() {
    let fx = fixture("symlink", "symlink");
    let card_id = card(&fx, "symlink escape");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    let error = outcome.error.unwrap_or_default();
    assert!(
        error.contains("symlink"),
        "the unsafe alias is reported: {error}"
    );
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_refuses_an_oversize_file() {
    let fx = fixture("oversize", "oversize");
    let card_id = card(&fx, "oversize file");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    let error = outcome.error.unwrap_or_default();
    assert!(
        error.contains("big.txt") && error.contains("too large"),
        "the limit is reported: {error}"
    );
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_fails_closed_on_a_deletion() {
    let fx = fixture("delete", "delete");
    let card_id = card(&fx, "deletion");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    let error = outcome.error.unwrap_or_default();
    assert!(
        error.contains("app.rs") && error.contains("missing"),
        "the deletion is reported, not skipped: {error}"
    );
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_attributes_a_dirty_file_restored_to_clean() {
    // The fixture repo carries an uncommitted maintainer edit in config.rs;
    // the agent restores it to the committed content. The turn changed the
    // path from its starting state, so the delta is attributed (base = the
    // dirty starting revision), even though the file ends clean.
    let fx = fixture("restore-dirty", "restore-dirty");
    let card_id = card(&fx, "restore the dirty file");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    let candidate = outcome.checks["candidate_revision"]
        .as_str()
        .unwrap_or_default();
    let config = fx.repo.git(&["show", &format!("{candidate}:config.rs")]);
    assert!(config.status.success(), "{outcome:?}");
    let text = String::from_utf8_lossy(&config.stdout);
    assert!(
        text.contains("\"base\"") && !text.contains("maintainer"),
        "the restored committed content is the attributed result: {text}"
    );
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_attributes_a_nested_new_file() {
    let fx = fixture("nested", "nested");
    let card_id = card(&fx, "nested file");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    let candidate = outcome.checks["candidate_revision"]
        .as_str()
        .unwrap_or_default();
    let shown = fx
        .repo
        .git(&["show", &format!("{candidate}:newdir/deep/file.txt")]);
    assert!(
        shown.status.success(),
        "the nested new file is in the verified candidate: {outcome:?}"
    );
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_refuses_binary_content() {
    let fx = fixture("binary", "binary");
    let card_id = card(&fx, "binary file");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    let error = outcome.error.unwrap_or_default();
    assert!(
        error.contains("UTF-8"),
        "binary content is refused, never recorded lossily: {error}"
    );
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_refuses_an_unverifiable_git_state() {
    let fx = fixture("git-fail", "git-fail");
    let card_id = card(&fx, "git failure");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    // The agent made the checkout root unreadable; restore it so cleanup can
    // remove the fixture.
    std::fs::set_permissions(
        fx.repo.root.as_path(),
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    let error = outcome.error.unwrap_or_default();
    assert!(
        error.contains("Git status failed"),
        "the failed snapshot is reported, not treated as clean: {error}"
    );
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_selects_before_prompt() {
    let fx = fixture("model", "model");
    let card_id = card(&fx, "explicit model");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, Some("chosen"))))
        .unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    let candidate = outcome.checks["candidate_revision"].as_str().unwrap();
    assert_eq!(
        fx.repo
            .git(&["show", &format!("{candidate}:prompt-model.txt")])
            .stdout,
        b"chosen"
    );
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_stops_before_prompt_on_unconfirmed_model() {
    let fx = fixture("reject", "reject");
    let card_id = card(&fx, "unconfirmed model");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, Some("chosen"))))
        .unwrap();
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    assert!(outcome
        .error
        .unwrap_or_default()
        .contains("did not confirm"));
    assert!(!fx.repo.root.join("prompt-model.txt").exists());
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_rejects_unknown_registration_without_touching_the_card() {
    let fx = fixture("unknown", "happy");
    let card_id = card(&fx, "unknown target");
    let error = fx
        .controller
        .auto_run_card_with(
            &card_id,
            3,
            Some(AcpCardTarget {
                agent: "no-such-agent".into(),
                model_id: None,
            }),
        )
        .unwrap_err();
    assert!(
        error.contains("Unknown ACP registration"),
        "the honest reason is reported: {error}"
    );
    // Nothing was reserved: the card is untouched and has no attempts.
    assert!(fx.controller.board.attempts(&card_id).unwrap().is_empty());
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_blocks_unsupported_combinations_honestly() {
    // Plan mode.
    let fx = fixture("plan-mode", "happy");
    let card_id = card(&fx, "plan mode");
    let mut settings = fx.controller.board.project_settings(&fx.project).unwrap();
    settings.plan_mode = true;
    fx.controller
        .board
        .set_project_settings(&fx.project, &settings)
        .unwrap();
    let error = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap_err();
    assert!(error.contains("plan mode"), "{error}");
    assert!(fx.controller.board.attempts(&card_id).unwrap().is_empty());

    // A cost limit the external agent cannot meter.
    let mut settings = fx.controller.board.project_settings(&fx.project).unwrap();
    settings.plan_mode = false;
    settings.max_cost_usd = Some(5.0);
    fx.controller
        .board
        .set_project_settings(&fx.project, &settings)
        .unwrap();
    let error = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap_err();
    assert!(error.contains("cannot meter"), "{error}");
    assert!(fx.controller.board.attempts(&card_id).unwrap().is_empty());

    // An empty model_id is not a target.
    let error = fx
        .controller
        .auto_run_card_with(
            &card_id,
            3,
            Some(AcpCardTarget {
                agent: fx.agent.clone(),
                model_id: Some("  ".into()),
            }),
        )
        .unwrap_err();
    assert!(error.contains("model_id"), "{error}");
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_does_not_fall_back_to_a_provider() {
    // With no provider configured the hosted loop cannot run; an ACP target
    // must still complete the run instead of failing or switching routes.
    let fx = fixture("no-provider", "happy");
    let card_id = card(&fx, "no provider");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_run_request_parsing_at_the_api_boundary() {
    let fx = fixture("api", "happy");
    let card_id = card(&fx, "api boundary");
    let path = format!("/api/cards/{card_id}/auto-run");
    let api = harness::server::Api::new(fx.controller.clone());
    let (status, _) = api.handle("POST", &path, r#"{"acp":{"agent":"unknown"}}"#);
    assert_eq!(
        status, 401,
        "ACP needs sign-in even when ordinary runs are open"
    );
    let admin = fx
        .controller
        .auth
        .setup_owner("owner", "test-password")
        .unwrap()
        .unwrap();
    fx.controller
        .auth
        .set_password("operator", harness::auth::Role::Operator, "test-password")
        .unwrap();
    let operator = fx
        .controller
        .auth
        .authenticate("operator", "test-password")
        .unwrap()
        .unwrap();
    let api = harness::server::Api::new(fx.controller.clone());
    let path = format!("/api/cards/{card_id}/auto-run");
    let call = |body: &serde_json::Value| {
        api.handle_with_auth(
            "POST",
            &path,
            &body.to_string(),
            Some(operator.token.as_str()),
        )
    };
    // An unknown field in the target is rejected, not ignored.
    let (status, body) = call(&json!({"acp": {"agent": fx.agent.clone(), "bogus": true}}));
    assert_eq!(status, 400, "{body}");
    let (status, body) =
        api.handle_with_auth("POST", &path, "{\"acp\":", Some(operator.token.as_str()));
    assert_eq!(status, 400, "{body}");
    // An unknown registration reports the honest reason.
    let (status, body) = call(&json!({"acp": {"agent": "no-such-agent"}}));
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("Unknown ACP registration"), "{body}");
    // The operator role reaches the handler: the refusals above are request
    // errors, never authorization failures, and nothing was reserved.
    assert!(fx.controller.board.attempts(&card_id).unwrap().is_empty());
    drop(admin);
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}

#[test]
fn acp_card_turn_is_not_cut_off_by_the_default_command_hold() {
    let fx = fixture("slow", "slow");
    let owner = fx
        .controller
        .auth
        .setup_owner("owner", "fixture-password")
        .unwrap()
        .unwrap();
    let api = harness::server::Api::new(fx.controller.clone());
    // A turn belongs to the card budget, not to the hold of one command.
    let (status, body) = api.handle_with_auth(
        "PUT",
        "/api/resources/settings",
        &json!({"quiet_enabled":true,"build_commands":["cargo"],"default_hold_seconds":1,
            "max_hold_seconds":7200,"max_wait_seconds":600,"backfill_seconds":0})
        .to_string(),
        Some(&owner.token),
    );
    assert_eq!(status, 200, "{body}");
    let card_id = card(&fx, "slow work");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "review", "{outcome:?}");
}

#[test]
fn acp_card_run_does_not_complete_a_turn_that_stopped_early() {
    let fx = fixture("cut", "cut");
    let card_id = card(&fx, "stop at a limit");
    let outcome = fx
        .controller
        .auto_run_card_with(&card_id, 3, Some(target(&fx, None)))
        .unwrap();
    assert_eq!(outcome.status, "failed", "{outcome:?}");
    assert!(
        outcome.error.unwrap_or_default().contains("max_tokens"),
        "the stop reason is reported"
    );
    drop(fx.controller);
    std::fs::remove_dir_all(&fx.state).unwrap();
}
