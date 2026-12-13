//! Windows-only tool-surface checks for the W6 ConPTY wiring: `managed_shell`
//! runs through a persistent terminal session under `Mode::Off`, and the
//! sandbox policy refusal is never weakened into an implicit fallback.
//! These run on the ci.yml windows-latest job; they only compile here
//! (`cargo check --tests --target x86_64-pc-windows-gnu`).
#![cfg(windows)]

use harness::board::Board;
use harness::fixture::DisposableRepo;
use harness::sandbox::{Mode, ProjectSettings};
use harness::tools::{args, NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::json;
use std::sync::Arc;

struct Fixture {
    repo: DisposableRepo,
    _state: DisposableRepo,
    ctx: ToolContext<'static>,
}

fn fixture(mode: Mode) -> Fixture {
    let repo = DisposableRepo::new("windows-terminal-tool");
    let state_repo = DisposableRepo::new("windows-terminal-state");
    let state = state_repo.root.join("state");
    std::fs::create_dir_all(&state).expect("create the state directory");
    let board = Arc::new(Board::open_in_memory().expect("open the board"));
    let project = board.create_project("demo").expect("create the project");
    let mut settings = ProjectSettings::default();
    settings.sandbox.mode = mode;
    board
        .set_project_settings(&project.id, &settings)
        .expect("set the project sandbox mode");
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(repo.workspace()),
        card_id: "card-1".to_string(),
        owner: "worker".to_string(),
        services: ToolServices {
            project: Some(project.id.clone()),
            state_dir: Some(state),
            ..ToolServices::default()
        },
        board: Some(board.clone()),
        journal: None,
    };
    Fixture {
        repo,
        _state: state_repo,
        ctx,
    }
}

fn call(
    fx: &Fixture,
    tool: &str,
    command: serde_json::Value,
) -> Result<String, harness::tools::ToolError> {
    let registry = ToolRegistry::builtins();
    let egress = ToolEgress {
        policy: NetworkPolicy::Online,
    };
    let args = match tool {
        "managed_shell" => args(&[("command", command)]),
        _ => args(&[("action", command)]),
    };
    registry
        .call(tool, &args, &fx.ctx, &egress)
        .map(|result| result.output)
}

#[test]
fn managed_shell_never_falls_back_to_an_unconfined_terminal() {
    for mode in [Mode::Required, Mode::BestEffort] {
        let fx = fixture(mode);
        let outside = fx._state.root.join("outside.txt");
        std::fs::write(&outside, "outside-marker").unwrap();
        let script = format!(
            "if ([IO.File]::Exists('{}')) {{ Write-Output 'outside-visible' }} else {{ Write-Output 'outside-denied' }}",
            outside.display().to_string().replace('\'', "''")
        );
        match call(&fx, "managed_shell", json!(script)) {
            Ok(output) => {
                assert!(output.contains("outside-denied"), "{mode:?}: {output}");
                assert!(!output.contains("outside-visible"), "{mode:?}: {output}");
            }
            Err(err) => assert!(
                err.to_string().contains("worker sandbox required"),
                "{mode:?} unexpected refusal: {err}"
            ),
        }
    }
}

#[test]
fn mode_off_runs_commands_through_a_persistent_terminal_session() {
    let fx = fixture(Mode::Off);
    let sub = fx.repo.root.join("nested");
    std::fs::create_dir_all(&sub).expect("create the nested directory");
    // A relative read checks the directory itself even when TEMP uses an
    // 8.3 alias and PowerShell reports the long path.
    let marker = uuid::Uuid::new_v4().to_string();
    std::fs::write(sub.join("cwd.txt"), &marker).expect("write nested marker");
    let first = call(
        &fx,
        "managed_shell",
        json!("Set-Location -LiteralPath '.\\nested' -ErrorAction Stop; Write-Output 'marker-one'"),
    )
    .expect("Mode::Off runs the worker unconfined");
    assert!(first.contains("marker-one"), "output was: {first}");
    // The terminal footer proves the session ran; a bare fallback would not
    // carry it.
    assert!(
        first.contains("[terminal default"),
        "the output lacked the terminal footer: {first}"
    );
    // The session persists: the second command sees the cwd the first left.
    let second = call(
        &fx,
        "managed_shell",
        json!("Get-Content -LiteralPath '.\\cwd.txt' -Raw -ErrorAction Stop"),
    )
    .expect("the session stays open for the next command");
    assert!(
        second.contains(&marker),
        "the session did not persist the cwd: {second}"
    );
    // And the management tool sees the session the commands created.
    let listed = call(&fx, "terminal", json!("list")).expect("terminal management works");
    assert!(listed.contains("default"), "terminal list was: {listed}");
}
