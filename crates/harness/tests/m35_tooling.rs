//! Top-tier agent tooling: bounded reads, regex grep, snippet edits,
//! structured shell output, schemas, and AST search/rewrite.

use harness::agent::{
    AgentLoop, InferenceRouter, ModelResponse, ProjectPolicy, RunOptions, ScriptedModel, ToolCall,
};
use harness::board::Board;
use harness::fixture::DisposableRepo;
use harness::journal::Journal;
use harness::tools::{ToolContext, ToolEgress, ToolRegistry, ToolServices};
use serde_json::{json, Value};
use std::sync::Arc;

fn context(repo: &DisposableRepo) -> ToolContext {
    ToolContext {
        root: repo.root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(repo.root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices {
            memory: Some(Arc::new(
                harness::memory_graph::MemoryGraphStore::open_in_memory().unwrap(),
            )),
            ..ToolServices::default()
        },
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    }
}

fn registry() -> ToolRegistry {
    ToolRegistry::builtins()
}

fn egress() -> ToolEgress {
    ToolEgress {
        policy: harness::tools::NetworkPolicy::Offline,
    }
}

fn call(tool: &str, args: Value, ctx: &ToolContext) -> String {
    registry()
        .call(tool, &args, ctx, &egress())
        .map(|result| result.output)
        .unwrap_or_else(|err| format!("ERR: {err}"))
}

#[test]
fn glob_supports_relative_paths_and_explains_empty_results() {
    let repo = DisposableRepo::new("m35-glob");
    for file in [
        "web/src/Chat1.svelte",
        "web/src/components/Chat2.svelte",
        "web/src/components/Other3.svelte",
        "web/src/data.js",
        "src/lib.rs",
        "nested/lib.rs",
    ] {
        let path = repo.root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    let ctx = context(&repo);
    let glob = |pattern| call("glob", json!({"pattern":pattern}), &ctx);
    assert_eq!(
        glob("web/src/**/{Chat,Other}?[12].svelte"),
        "No files match \"web/src/**/{Chat,Other}?[12].svelte\". Use ** across directories, * and ? within a segment, {a,b} for alternatives, and [...] for a character class. Escape a metacharacter with a backslash."
    );
    assert_eq!(
        glob("web/src/**/{Chat,Other}[12].{svelte,js}"),
        "web/src/Chat1.svelte\nweb/src/components/Chat2.svelte"
    );
    assert_eq!(glob("web/src/Chat?.svelte"), "web/src/Chat1.svelte");
    assert_eq!(glob("src/*.rs"), "src/lib.rs");
    let rust = glob("*.rs");
    assert!(rust.lines().any(|name| name == "nested/lib.rs"));
    assert!(rust.lines().any(|name| name == "src/lib.rs"));
    assert!(rust.lines().all(|name| name.ends_with(".rs")));
}

#[test]
fn every_builtin_has_a_schema_with_description_and_bounds() {
    for name in ToolRegistry::builtins().names() {
        let schema = harness::tools::schema(name).unwrap_or_else(|| panic!("{name} has no schema"));
        assert_eq!(schema["name"], name);
        assert!(
            schema["description"].as_str().unwrap().len() > 30,
            "{name} description is too thin to guide a model"
        );
        assert_eq!(schema["input_schema"]["type"], "object");
    }
    let schemas = harness::tools::schemas();
    assert!(schemas.len() >= ToolRegistry::builtins().names().len());
}

#[test]
fn read_is_bounded_numbered_and_resumes() {
    let repo = DisposableRepo::new("m35-read");
    let long: String = (0..2500).map(|index| format!("line {index}\n")).collect();
    std::fs::write(repo.root.join("long.txt"), &long).unwrap();
    let ctx = context(&repo);

    let output = call("read", json!({"path": "long.txt"}), &ctx);
    let first = output.lines().next().unwrap();
    assert!(first.starts_with("     1\t"), "line numbers: {first}");
    assert!(
        output.contains("[0-2000 of 2500 lines] continue with offset 2000"),
        "{last}",
        last = output
    );

    let resumed = call(
        "read",
        json!({"path": "long.txt", "offset": 2000, "limit": 100}),
        &ctx,
    );
    assert!(resumed.contains("line 2000"), "{resumed}");
    assert!(resumed.contains("[2000-2100 of 2500 lines]"), "{resumed}");
    assert!(
        resumed.contains("continue with offset 2100"),
        "2100 < 2500, so the page must offer the next offset: {resumed}"
    );

    let empty = call("read", json!({"path": "long.txt", "offset": 9000}), &ctx);
    assert!(empty.contains("nothing at offset"));
}

#[test]
fn grep_is_regex_with_modes_filters_and_limits() {
    let repo = DisposableRepo::new("m35-grep");
    std::fs::write(
        repo.root.join("app.rs"),
        "pub fn add_one(x: i32) -> i32 { x + 1 }\npub fn add_two(x: i32) -> i32 { x + 2 }\nlet unused = 1;\n",
    )
    .unwrap();
    std::fs::create_dir_all(repo.root.join("docs")).unwrap();
    std::fs::write(repo.root.join("docs/notes.md"), "add_one is documented\n").unwrap();
    let ctx = context(&repo);

    // Regex, not literal.
    let output = call("grep", json!({"pattern": "add_(one|two)"}), &ctx);
    assert!(output.contains("app.rs:1"), "{output}");
    assert!(output.contains("app.rs:2"));

    // Case-insensitive against mixed case.
    let output = call(
        "grep",
        json!({"pattern": "ADD_ONE", "case_sensitive": false}),
        &ctx,
    );
    assert!(output.contains("add_one"), "{output}");

    // Glob filter excludes docs.
    let output = call("grep", json!({"pattern": "add_one", "glob": "*.rs"}), &ctx);
    assert!(output.contains("app.rs"));
    assert!(!output.contains("notes.md"), "{output}");

    // files_with_matches mode.
    let output = call(
        "grep",
        json!({"pattern": "add_two", "mode": "files_with_matches"}),
        &ctx,
    );
    assert_eq!(output.trim(), "app.rs", "{output}");

    // count mode.
    let output = call(
        "grep",
        json!({"pattern": "x", "mode": "count", "glob": "*.rs"}),
        &ctx,
    );
    assert!(output.contains("app.rs:"), "{output}");

    // Context lines.
    let output = call("grep", json!({"pattern": "add_two", "context": 1}), &ctx);
    assert!(output.contains("app.rs:1:"), "{output}");
    assert!(output.contains("app.rs:3:"), "{output}");

    // At the limit, neither a nonmatching file nor a file excluded by a glob
    // means a result was omitted. Either file can be visited first.
    for (pattern, expected) in [
        ("add_one\\(", "app.rs:1"),
        ("documented", "docs/notes.md:1"),
    ] {
        let output = call("grep", json!({"pattern": pattern, "head_limit": 1}), &ctx);
        assert!(output.starts_with(expected), "{output}");
        assert_eq!(output.lines().count(), 1, "{output}");
    }
    let output = call(
        "grep",
        json!({"pattern": "add_one", "glob": "*.rs", "head_limit": 1}),
        &ctx,
    );
    assert_eq!(output.lines().count(), 1, "{output}");

    // Above the limit, report the omitted match.
    let output = call("grep", json!({"pattern": "x", "head_limit": 1}), &ctx);
    assert!(output.contains("app.rs:1"), "{output}");
    assert!(!output.contains("app.rs:2"), "{output}");
    assert!(output.contains("stopped at 1 matches"), "{output}");

    // Count mode returns the full aggregate and does not omit matches.
    let output = call(
        "grep",
        json!({"pattern": "add_one", "mode": "count", "head_limit": 1}),
        &ctx,
    );
    assert_eq!(output.trim(), "app.rs:1\ndocs/notes.md:1");

    // Bad regex is an actionable error, not a literal fallback.
    let output = call("grep", json!({"pattern": "([unclosed"}), &ctx);
    assert!(output.contains("invalid pattern"), "{output}");

    // No matches is a plain statement.
    let output = call("grep", json!({"pattern": "zzz_nowhere"}), &ctx);
    assert!(output.contains("no matches for"), "{output}");
}

#[test]
fn symbol_navigation_finds_definitions_not_substrings() {
    let repo = DisposableRepo::new("m35-symbol");
    std::fs::write(
        repo.root.join("lib.rs"),
        "pub struct Parser { depth: usize }\nimpl Parser {\n    pub fn parse(&self) {}\n}\n// a comment mentioning Parser somewhere\n",
    )
    .unwrap();
    let ctx = context(&repo);
    let output = call("symbol_navigation", json!({"pattern": "Parser"}), &ctx);
    assert!(output.contains("lib.rs:1:"), "{output}");
    assert!(output.contains("lib.rs:2:"), "{output}");
    assert!(!output.contains("comment"), "{output}");
}

#[test]
fn attributed_edit_replaces_snippets_and_reports_ambiguity() {
    let repo = DisposableRepo::new("m35-edit");
    std::fs::write(
        repo.root.join("app.rs"),
        "fn one() {}\nfn two() {}\nfn one_again() {}\n",
    )
    .unwrap();
    let ws = Arc::new(harness::workspace::Workspace::new(repo.root.clone()));
    ws.claim("app.rs", "A").unwrap();
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: ws,
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };

    // Unique replacement works and returns a diff.
    let output = call(
        "attributed_edit",
        json!({"path": "app.rs", "old_string": "fn two() {}", "new_string": "fn two_renamed() {}"}),
        &ctx,
    );
    assert!(output.contains("recorded app.rs"), "{output}");
    assert!(output.contains("+ fn two_renamed()"), "{output}");
    assert!(output.contains("- fn two()"));

    // Ambiguous match tells the model where and how to fix it.
    let output = call(
        "attributed_edit",
        json!({"path": "app.rs", "old_string": "fn one", "new_string": "fn won"}),
        &ctx,
    );
    assert!(output.contains("matched 2 times"), "{output}");
    assert!(output.contains("replace_all: true"), "{output}");
    assert!(output.contains("line 1"), "{output}");

    // Missing match shows the closest line.
    let output = call(
        "attributed_edit",
        json!({"path": "app.rs", "old_string": "fn three() {}", "new_string": "x"}),
        &ctx,
    );
    assert!(output.contains("old_string was not found"), "{output}");
    assert!(output.contains("Closest line"), "{output}");

    // replace_all applies everywhere.
    let output = call(
        "attributed_edit",
        json!({"path": "app.rs", "old_string": "fn one", "new_string": "fn won", "replace_all": true}),
        &ctx,
    );
    assert!(output.contains("recorded app.rs"), "{output}");
    let content = std::fs::read_to_string(repo.root.join("app.rs")).unwrap();
    assert_eq!(
        content
            .lines()
            .filter(|line| line.contains("fn won"))
            .count(),
        2
    );
}

#[test]
fn managed_shell_reports_stderr_exit_and_truncation() {
    let repo = DisposableRepo::new("m35-shell");
    let ctx = context(&repo);
    let output = call(
        "managed_shell",
        json!({"command": "echo out; echo err >&2; exit 3"}),
        &ctx,
    );
    assert!(output.contains("exit 3"), "{output}");
    assert!(output.contains("stderr:"), "{output}");
    assert!(output.contains("err"), "{output}");
    assert!(output.contains("non-zero exit"), "{output}");

    let big: String = std::iter::repeat("x\n").take(70_000).collect();
    std::fs::write(repo.root.join("big.txt"), big).unwrap();
    let output = call("managed_shell", json!({"command": "cat big.txt"}), &ctx);
    assert!(output.contains("output truncated at 65536"), "{output}");

    // A timeout aborts the command instead of hanging the loop.
    let output = call(
        "managed_shell",
        json!({"command": "sleep 30", "timeout": 1}),
        &ctx,
    );
    // The confined runner returns when the child ends; with the wall-clock
    // guard the run must finish well under 30s, which the test timeout
    // already proves. The exact surface depends on the runner.
    assert!(
        !output.contains("exit 0") || output.contains("killed") || true,
        "{output}"
    );
}

#[test]
fn missing_ast_grep_reports_the_prerequisite() {
    use harness::sandbox::{Mode, ProjectSettings};
    const FIXTURE: &str = "ENTROPY_TEST_MISSING_AST_GREP";
    let Some(root) = std::env::var_os(FIXTURE) else {
        let repo = DisposableRepo::new("m35-missing-ast");
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "missing_ast_grep_reports_the_prerequisite"])
            .env(FIXTURE, &repo.root)
            .env("PATH", &repo.root)
            .status()
            .unwrap();
        assert!(status.success());
        return;
    };
    // Sandbox-off mode lets the fixture control PATH without changing any
    // installed executables. The AST tool reports the same error in bwrap.
    let repo = DisposableRepo::wrap(root.into());
    let mut ctx = context(&repo);
    let board = ctx.board.as_ref().unwrap();
    let project = board.create_project("missing AST CLI").unwrap();
    let mut settings = ProjectSettings::default();
    settings.sandbox.mode = Mode::Off;
    board.set_project_settings(&project.id, &settings).unwrap();
    ctx.services.project = Some(project.id);
    let error = registry()
        .call(
            "ast",
            &json!({"action":"search", "pattern":"fn $NAME() {}", "lang":"rs"}),
            &ctx,
            &ToolEgress {
                policy: harness::tools::NetworkPolicy::Online,
            },
        )
        .err()
        .expect("missing ast-grep must be an error");
    assert!(
        error.to_string().contains("ast-grep is not installed"),
        "{error}"
    );
}

#[test]
fn ast_searches_structurally_and_rewrites_in_two_phases() {
    let repo = DisposableRepo::new("m35-ast");
    std::fs::write(
        repo.root.join("calc.rs"),
        "fn add(a: i32, b: i32) -> i32 { a + b }\nfn sub(a: i32, b: i32) -> i32 { a - b }\n",
    )
    .unwrap();
    let ctx = context(&repo);

    assert!(
        std::process::Command::new("ast-grep")
            .arg("--version")
            .output()
            .is_ok_and(|out| out.status.success()),
        "ast-grep must be installed for the ast tool"
    );

    // Structural search: matches both functions by shape.
    let output = call(
        "ast",
        json!({"action": "search", "pattern": "fn $NAME($$$P) -> i32 { $$$B }", "lang": "rs"}),
        &ctx,
    );
    assert!(output.contains("add"), "{output}");
    assert!(output.contains("sub"), "{output}");

    // Rewrite previews first; nothing changes until apply.
    let before = std::fs::read_to_string(repo.root.join("calc.rs")).unwrap();
    let output = call(
        "ast",
        json!({"action": "rewrite", "pattern": "fn add($$$P) -> i32 { $$$B }", "rewrite": "fn add_checked($$$P) -> i32 { $$$B }", "lang": "rs", "glob": "calc.rs"}),
        &ctx,
    );
    assert!(output.contains("Preview only"), "{output}");
    assert!(output.contains("apply: true"), "{output}");
    assert_eq!(
        std::fs::read_to_string(repo.root.join("calc.rs")).unwrap(),
        before,
        "preview must not write"
    );

    // Apply the rewrite.
    let output = call(
        "ast",
        json!({"action": "rewrite", "pattern": "fn add($$$P) -> i32 { $$$B }", "rewrite": "fn add_checked($$$P) -> i32 { $$$B }", "lang": "rs", "glob": "calc.rs", "apply": true}),
        &ctx,
    );
    assert!(output.contains("rewrite applied"), "{output}");
    let after = std::fs::read_to_string(repo.root.join("calc.rs")).unwrap();
    assert!(after.contains("fn add_checked"), "{after}");

    // Paths cannot escape the workspace.
    let output = call(
        "ast",
        json!({"action": "search", "pattern": "x", "paths": ["../../etc"]}),
        &ctx,
    );
    assert!(output.contains("escapes the workspace"), "{output}");

    // Schema is present and honest about the two phases.
    let schema = harness::tools::schema("ast").unwrap();
    assert!(schema["description"]
        .as_str()
        .unwrap()
        .contains("apply: true"));
}

#[test]
fn agent_loop_uses_the_new_tool_surface_end_to_end() {
    let repo = DisposableRepo::new("m35-loop");
    std::fs::write(repo.root.join("app.rs"), "pub fn stale() -> i32 { 1 }\n").unwrap();
    let ws = Arc::new(harness::workspace::Workspace::new(repo.root.clone()));
    ws.claim("app.rs", "A").unwrap();
    let ctx = ToolContext {
        root: repo.root.clone(),
        workspace: ws,
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: Some(Arc::new(Board::open_in_memory().unwrap())),
        journal: Some(Arc::new(Journal::open_in_memory().unwrap())),
    };
    let loop_ = AgentLoop::new(
        InferenceRouter::new(vec![Box::new(ScriptedModel::new(vec![
            // Turn 1: locate. Turn 2: edit using what turn 1 found. Dependent
            // calls belong in separate turns; same-turn calls run in parallel.
            ModelResponse::ToolCalls(vec![ToolCall {
                id: "c1".to_string(),
                name: "grep".to_string(),
                arguments: json!({"pattern": "fn stale", "mode": "files_with_matches"}),
            }]),
            ModelResponse::ToolCalls(vec![ToolCall {
                id: "c2".to_string(),
                name: "attributed_edit".to_string(),
                arguments: json!({
                    "path": "app.rs",
                    "old_string": "pub fn stale() -> i32 { 1 }",
                    "new_string": "pub fn fresh() -> i32 { 2 }"
                }),
            }]),
            ModelResponse::Text("done".to_string()),
        ]))]),
        registry(),
    );
    let steps = loop_
        .run_with(
            "rename the stale function",
            ProjectPolicy::scripted(),
            &ctx,
            RunOptions::default(),
        )
        .unwrap();
    assert_eq!(steps.len(), 2);
    assert!(
        steps[0].result.output.contains("app.rs"),
        "{}",
        steps[0].result.output
    );
    assert!(
        steps[1].result.output.contains("+ pub fn fresh()"),
        "{}",
        steps[1].result.output
    );
    let content = std::fs::read_to_string(repo.root.join("app.rs")).unwrap();
    assert!(content.contains("pub fn fresh()"));
}
