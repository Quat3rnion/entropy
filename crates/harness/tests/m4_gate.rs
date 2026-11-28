use harness::assembler::assemble;
use harness::board::Board;
use harness::budget::{Budget, BudgetLedger};
use harness::delegation::{ChildSpec, Delegation};
use harness::fixture::DisposableRepo;
use harness::messaging::{Channel, Delivery, MessageKind, Messaging, MessagingTool};
use harness::verifier::{verify, CheckOutcome};

const V2_API: &str = r#"
pub fn output() -> &'static str { "v2:7" }
#[test]
fn emits_v2() { assert_eq!(output(), "v2:7"); }
"#;

const CLI: &str = r#"
pub fn parse(s: &str) -> Option<u32> {
    s.strip_prefix("$VERSION:")?.parse().ok()
}
#[test]
fn parses_its_contract() { assert_eq!(parse("$VERSION:7"), Some(7)); }
"#;

const API_SUITE: &str = "rustc --test app.rs -o api-suite && ./api-suite";
const CLI_SUITE: &str = "rustc --test parser.rs -o cli-suite && ./cli-suite";
const END_TO_END: &str = r#"rustc --test - -o end-to-end <<'RS' && ./end-to-end
#[path = "app.rs"]
mod api;
#[path = "parser.rs"]
mod cli;
#[test]
fn cli_reads_real_api_output() { assert_eq!(cli::parse(api::output()), Some(7)); }
RS"#;

#[test]
fn two_green_children_can_make_a_red_parent_until_the_offline_handoff_is_replayed() {
    let repo = DisposableRepo::new("m4-gate");
    let board = Board::open_in_memory().unwrap();
    let ws = repo.workspace();
    let budgets = BudgetLedger::open_in_memory().unwrap();
    let project = board.create_project("API and CLI").unwrap();
    let parent = board
        .create_card(&project.id, "Parse API output", "", 0, &[])
        .unwrap();
    budgets
        .set_budget(&parent.id, &Budget::bounded(120, 20, 2))
        .unwrap();
    let delegation = Delegation::open(&repo.path("delegation.db"), &board, &budgets, &ws).unwrap();
    delegation
        .name_owner(&parent.id, "integrator", &["app.rs", "parser.rs"])
        .unwrap();
    let v1 = delegation
        .accept_contract(&parent.id, "integrator", None, "v1:<u32>")
        .unwrap();
    let assign = |worker, title, file| {
        delegation
            .delegate(
                &parent.id,
                "integrator",
                ChildSpec {
                    title,
                    worker,
                    deliverable: title,
                    files: &[file],
                    dependencies: &[],
                },
            )
            .unwrap()
    };
    let api = assign("api", "Emit the wire format", "app.rs");
    let cli = assign("cli", "Parse the wire format", "parser.rs");
    assert_eq!(api.contract, v1);
    assert_eq!(cli.contract, v1);
    for id in [&api.card_id, &cli.card_id] {
        board.ready(id).unwrap();
        board.mark_running(id).unwrap();
    }

    let mail_path = repo.path("mail.db");
    let mail = Messaging::open(&mail_path).unwrap();
    let channel = Channel::Feature(parent.id.clone());
    let api_worker = mail.worker(&project.id, "api").unwrap();
    api_worker.join(&channel).unwrap();
    {
        let cli_worker = mail.worker(&project.id, "cli").unwrap();
        cli_worker.join(&channel).unwrap();
        delegation
            .edit_child(
                &cli.card_id,
                "cli",
                "parser.rs",
                &CLI.replace("$VERSION", "v1"),
            )
            .unwrap();
        assert!(cli_worker.unread(10).unwrap().is_empty());
    }

    api_worker
        .post(&channel, "Proposal: v2:<u32>", &["cli"])
        .unwrap();
    assert_eq!(delegation.contract(&parent.id).unwrap(), v1);
    let v2 = delegation
        .accept_contract(&parent.id, "integrator", Some(1), "v2:<u32>")
        .unwrap();
    delegation
        .edit_child(&api.card_id, "api", "app.rs", V2_API)
        .unwrap();
    let handoff = api_worker
        .call(MessagingTool::Ask {
            recipient: "cli".into(),
            body: format!(
                "Accepted contract {} {}: {}",
                v2.version, v2.revision, v2.text
            ),
        })
        .unwrap()
        .as_i64()
        .unwrap();
    for id in [&api.card_id, &cli.card_id] {
        board.request_review(id).unwrap();
        assert!(delegation.authorize_target(id, "integrator").is_err());
    }

    let api_proof = verify(&repo, &ws, &api.card_id, API_SUITE).unwrap();
    let cli_proof = verify(&repo, &ws, &cli.card_id, CLI_SUITE).unwrap();
    assert_eq!(api_proof.candidate, CheckOutcome::Passed);
    assert_eq!(cli_proof.candidate, CheckOutcome::Passed);
    println!(
        "API child {} {:?}: {API_SUITE}",
        api_proof.candidate_revision, api_proof.candidate
    );
    println!(
        "CLI child {} {:?}: {CLI_SUITE}",
        cli_proof.candidate_revision, cli_proof.candidate
    );
    let red = assemble(&delegation, &repo, &parent.id, "integrator").unwrap();
    assert_eq!(red.contract(), &v2);
    assert_eq!(
        red.files().map(|(path, _)| path).collect::<Vec<_>>(),
        ["app.rs", "parser.rs"]
    );
    let (failed, output) = red.verify_with_output(&repo, END_TO_END).unwrap();
    assert_eq!(failed.candidate, CheckOutcome::Failed);
    let red_output = String::from_utf8(output.unwrap().stdout).unwrap();
    assert!(red_output.contains("left: None"), "{red_output}");
    assert!(red_output.contains("right: Some(7)"), "{red_output}");
    println!(
        "Parent {} {:?} (before handoff)",
        failed.candidate_revision, failed.candidate
    );
    print!("{red_output}");

    drop(mail);
    let mail = Messaging::open(&mail_path).unwrap();
    let cli_worker = mail.worker(&project.id, "cli").unwrap();
    let unread = cli_worker.unread(10).unwrap();
    assert_eq!(unread.len(), 2);
    assert_eq!(unread[0].message.body, "Proposal: v2:<u32>");
    cli_worker
        .process(unread[0].message.id, Delivery::Ack)
        .unwrap();
    assert_eq!(unread[1].message.id, handoff);
    let accepted = delegation.contract(&parent.id).unwrap();
    assert_eq!(
        unread[1].message.body,
        format!(
            "Accepted contract {} {}: {}",
            accepted.version, accepted.revision, accepted.text
        )
    );
    let version = accepted.text.strip_suffix(":<u32>").unwrap();
    ws.handoff("parser.rs", "cli", 0).unwrap();
    delegation
        .edit_child(
            &cli.card_id,
            "cli",
            "parser.rs",
            &CLI.replace("$VERSION", version),
        )
        .unwrap();
    cli_worker
        .process(handoff, Delivery::Reply("CLI updated".into()))
        .unwrap();
    assert!(cli_worker
        .process(handoff, Delivery::Reply("Duplicate".into()))
        .is_err());
    assert!(cli_worker.unread(10).unwrap().is_empty());
    let answers = mail.worker(&project.id, "api").unwrap().unread(10).unwrap();
    assert_eq!(answers.len(), 1);
    assert_eq!(
        answers[0].message.kind,
        MessageKind::Reply { question: handoff }
    );
    println!(
        "Restored accepted contract {} via question {handoff}; one correlated reply",
        accepted.version
    );

    assert_eq!(
        verify(&repo, &ws, &cli.card_id, CLI_SUITE)
            .unwrap()
            .candidate,
        CheckOutcome::Passed
    );
    let green = assemble(&delegation, &repo, &parent.id, "integrator").unwrap();
    let (passed, output) = green.verify_with_output(&repo, END_TO_END).unwrap();
    assert_eq!(passed.candidate, CheckOutcome::Passed);
    assert_eq!(passed.base_revision, failed.base_revision);
    assert_eq!(passed.regression_command, failed.regression_command);
    assert_ne!(passed.candidate_revision, failed.candidate_revision);
    assert_eq!(
        red.verify(&repo, END_TO_END).unwrap().candidate,
        CheckOutcome::Failed
    );
    println!(
        "Parent {} {:?} (after handoff)",
        passed.candidate_revision, passed.candidate
    );
    print!("{}", String::from_utf8(output.unwrap().stdout).unwrap());
    println!(
        "Base {} {:?}; common regression:\n{}",
        passed.base_revision, passed.base, passed.regression_command
    );
}
