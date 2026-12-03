#![cfg(target_os = "linux")]

use harness::controller::Controller;
use harness::fixture::DisposableRepo;
use harness::server::Api;
use harness::tools::{NetworkPolicy, ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::sync::Arc;

const EDIT: &str = "pub async fn f(){let _x=1;}\n";
const FORMATTED: &str = "pub async fn f() {\n    let _x = 1;\n}\n";

struct Fixture {
    _host: DisposableRepo,
    repo: DisposableRepo,
    api: Api,
    route: String,
    ctx: ToolContext<'static>,
    tools: ToolRegistry,
}

impl Fixture {
    fn new() -> Self {
        let host = DisposableRepo::new("m68-state");
        let repo = DisposableRepo::new("m68-src");
        repo.write("Cargo.toml", "[package]\nedition = '2021'\n");
        let ctrl = Arc::new(Controller::open_fixture(&host.path("state"), 1).unwrap());
        let project = ctrl.board.create_project("formatters").unwrap().id;
        Self {
            api: Api::new(ctrl.clone()),
            route: format!("/api/projects/{project}/settings"),
            ctx: ToolContext {
                root: repo.root.clone(),
                workspace: Arc::new(repo.workspace()),
                card_id: "card".into(),
                owner: "agent".into(),
                services: ToolServices {
                    project: Some(project),
                    state_dir: Some(ctrl.dir.clone()),
                    ..Default::default()
                },
                board: Some(ctrl.board.clone()),
                journal: None,
            },
            tools: ToolRegistry::builtins(),
            _host: host,
            repo,
        }
    }

    fn settings(&self, method: &str, body: Value) -> Value {
        let (status, body) = self.api.handle(method, &self.route, &body.to_string());
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    fn edit(&self, after: &str) -> String {
        self.tools
            .call(
                "attributed_edit",
                &json!({"path": "app.rs", "after": after}),
                &self.ctx,
                &ToolEgress {
                    policy: NetworkPolicy::Online,
                },
            )
            .unwrap()
            .output
    }
}

#[test]
fn rustfmt_uses_manifest_edition_and_records_formatted_result() {
    let f = Fixture::new();
    let untouched = std::fs::read(f.repo.path("parser.rs")).unwrap();
    let output = f.edit(EDIT);
    assert!(output.contains("formatted with rustfmt"), "{output}");
    assert_eq!(
        std::fs::read_to_string(f.repo.path("app.rs")).unwrap(),
        FORMATTED
    );
    let deltas = f.ctx.workspace.deltas_for("card");
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].after, FORMATTED);
    assert_eq!(std::fs::read(f.repo.path("parser.rs")).unwrap(), untouched);
}

#[test]
fn formatter_failure_is_visible_without_discarding_the_edit() {
    let f = Fixture::new();
    let output = f.edit("fn broken( {\n");
    assert!(output.contains("formatter failed:"), "{output}");
    assert_eq!(
        f.ctx.workspace.deltas_for("card")[0].after,
        "fn broken( {\n"
    );
}

#[test]
fn project_can_disable_formatters_and_put_preserves_them_if_omitted() {
    let f = Fixture::new();
    assert_eq!(
        f.settings("GET", json!(null))["formatters"]["enabled"],
        true
    );
    f.settings("PATCH", json!({"formatters":{"enabled":false}}));
    let replaced = f.settings("PUT", json!({"local_only":true}));
    assert_eq!(replaced["formatters"]["enabled"], false);
    assert!(!f.edit(EDIT).contains("formatted"));
    assert_eq!(f.ctx.workspace.deltas_for("card")[0].after, EDIT);
}

#[test]
fn changing_sandbox_network_preserves_other_sandbox_fields() {
    let f = Fixture::new();
    f.settings(
        "PUT",
        json!({"sandbox":{"mode":"best_effort","browser_allowlist":["localhost:8123"]}}),
    );
    let patched = f.settings("PATCH", json!({"sandbox":{"network":"host"}}));
    assert_eq!(
        patched["sandbox"],
        json!({"mode":"best_effort","network":"host","browser_allowlist":["localhost:8123"]})
    );
}

#[test]
fn missing_formatter_is_skipped_and_reported_once() {
    let f = Fixture::new();
    f.settings(
        "PATCH",
        json!({"formatters":{"overrides":{"rs":"entropy-m68-missing-formatter"}}}),
    );
    let output = f.edit(EDIT);
    assert!(output.contains("formatter skipped:"), "{output}");
    assert!(output.contains("entropy-m68-missing-formatter"), "{output}");
    let output = ToolRegistry::builtins()
        .call(
            "attributed_edit",
            &json!({"path": "app.rs", "after": "fn g(){}\n"}),
            &f.ctx,
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .unwrap()
        .output;
    assert!(!output.contains("formatter skipped:"), "{output}");
}

#[test]
fn formatter_override_cannot_write_outside_workspace() {
    let f = Fixture::new();
    let canary = f._host.path("untouched");
    let command = format!("sh -c 'printf canary > \"{}\"'", canary.display());
    f.settings("PATCH", json!({"formatters":{"overrides":{"rs":command}}}));
    let output = f.edit(EDIT);
    assert!(output.contains("formatter failed:"), "{output}");
    assert!(!canary.exists());
}

#[test]
fn shell_formats_only_paths_it_applied_and_updates_attribution() {
    let f = Fixture::new();
    let untouched = std::fs::read(f.repo.path("parser.rs")).unwrap();
    let output = f.tools.call("managed_shell", &json!({
        "command":"printf 'pub async fn f(){let _x=1;}\\n' > app.rs; printf 'fn not_allowed(){}\\n' > parser.rs",
        "allowed": ["app.rs"],
    }), &f.ctx, &ToolEgress { policy: NetworkPolicy::Online }).unwrap().output;
    assert!(output.contains("formatted with rustfmt"), "{output}");
    assert_eq!(f.ctx.workspace.deltas_for("card")[0].after, FORMATTED);
    assert_eq!(std::fs::read(f.repo.path("parser.rs")).unwrap(), untouched);
}

#[test]
fn applied_structural_rewrite_records_the_formatted_text() {
    let f = Fixture::new();
    let claim = f.ctx.workspace.claim("app.rs", "agent").unwrap();
    let result = f
        .tools
        .call(
            "ast",
            &json!({
                "action": "rewrite", "apply": true, "lang": "rs",
                "pattern": "pub fn add($$$P) -> i32 { $$$B }",
                "rewrite": "pub fn add_new($$$P)->i32 { $$$B }",
                "paths": ["app.rs"],
            }),
            &f.ctx,
            &ToolEgress {
                policy: NetworkPolicy::Online,
            },
        )
        .unwrap();
    assert!(
        result.output.contains("formatted with rustfmt"),
        "{}",
        result.output
    );
    let delta = f.ctx.workspace.deltas_for("card").pop().unwrap();
    assert_eq!(delta.base_revision, claim.base_revision);
    assert_eq!(
        delta.after,
        "pub fn add_new(a: i32, b: i32) -> i32 {\n    a + b\n}\n"
    );
}

#[test]
fn redo_restores_the_formatted_edit() {
    use harness::provider_config::{AuthSource, ProviderKind};
    use tiny_http::{Response, Server};
    let f = Fixture::new();
    let controller = &f.api.controller;
    let project = f.ctx.services.project.as_deref().unwrap();
    harness::git_projects::locate(&controller.board, project, f.repo.root.to_str().unwrap())
        .unwrap();
    let session = controller
        .sessions
        .create("orchestrator", project, "edit test")
        .unwrap()
        .id;
    let original = std::fs::read(f.repo.path("app.rs")).unwrap();
    let server = Server::http("127.0.0.1:0").unwrap();
    controller
        .providers
        .create(
            "mock",
            ProviderKind::Local,
            "mock",
            Some(&format!("http://{}", server.server_addr())),
            AuthSource::None,
        )
        .unwrap();
    let mock = std::thread::spawn(move || {
        let replies = [
            json!({"choices":[{"message":{"tool_calls":[{"id":"edit","type":"function","function":{
                "name":"attributed_edit","arguments":json!({"path":"app.rs","after":EDIT}).to_string()
            }}]}}]}),
            json!({"choices":[{"message":{"content":"Done."}}]}),
        ];
        for reply in replies {
            let mut request = server
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap()
                .unwrap();
            std::io::copy(request.as_reader(), &mut std::io::sink()).unwrap();
            request
                .respond(Response::from_string(reply.to_string()))
                .unwrap();
        }
    });
    let chat = |input| {
        let result = controller
            .chat(project, Some(&session), input, None, None)
            .unwrap();
        assert!(result.error.is_none(), "{result:?}");
    };
    chat("Edit app.rs");
    mock.join().unwrap();
    assert_eq!(
        std::fs::read_to_string(f.repo.path("app.rs")).unwrap(),
        FORMATTED
    );
    chat("/undo");
    assert_eq!(std::fs::read(f.repo.path("app.rs")).unwrap(), original);
    chat("/redo");
    assert_eq!(
        std::fs::read_to_string(f.repo.path("app.rs")).unwrap(),
        FORMATTED
    );
}
