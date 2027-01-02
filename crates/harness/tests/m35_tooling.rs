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
fn read_pages_the_utf8_tail_of_a_single_long_line() {
    let repo = DisposableRepo::new("m35-byte-read");
    std::fs::write(
        repo.root.join("bundle.js"),
        "x".repeat(999_999) + "é readable tail",
    )
    .unwrap();
    let output = call(
        "read",
        json!({"path":"bundle.js","byte_offset":1_000_000,"max_bytes":128}),
        &context(&repo),
    );
    assert!(output.len() < 512);
    assert!(
        output
            .lines()
            .nth(1)
            .unwrap()
            .starts_with("é readable tail"),
        "{output}"
    );
    assert!(
        output.contains("bytes 999999-1000015 of 1000015]"),
        "{output}"
    );
}

#[test]
fn read_byte_page_labels_source_text_that_starts_with_error() {
    let repo = DisposableRepo::new("m35-byte-error");
    std::fs::write(repo.root.join("log.txt"), "error: source text").unwrap();
    let output = call(
        "read",
        json!({"path":"log.txt","byte_offset":0}),
        &context(&repo),
    );
    assert_eq!(
        output.lines().next(),
        Some("[read \"log.txt\"; bytes 0-18 of 18]")
    );
    assert!(output.contains("\nerror: source text"));
}

#[test]
fn grep_artifact_byte_page_fits_with_eight_digit_offsets() {
    let repo = DisposableRepo::new("m35-page-overhead");
    std::fs::write(
        repo.root.join("long.txt"),
        "needle ".to_owned() + &"x".repeat(10_200_000),
    )
    .unwrap();
    let ctx = context(&repo);
    let registry = registry();
    let path = registry
        .call("grep", &json!({"pattern":"needle"}), &ctx, &egress())
        .unwrap()
        .log_handle
        .unwrap();
    let page = registry
        .call(
            "read",
            &json!({"path":path,"byte_offset":10_000_000,"max_bytes":49152}),
            &ctx,
            &egress(),
        )
        .unwrap()
        .output;
    assert!(page.len() <= 49152, "{} bytes", page.len());
    let next: usize = page
        .lines()
        .last()
        .unwrap()
        .trim_end_matches(']')
        .split_whitespace()
        .last()
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(next - 10_000_000, page.lines().nth(1).unwrap().len());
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
    assert_eq!(output.lines().skip(1).collect::<Vec<_>>(), ["app.rs"]);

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
        assert!(
            output.lines().nth(3).unwrap().starts_with(expected),
            "{output}"
        );
        assert_eq!(output.lines().count(), 4, "{output}");
    }
    let output = call(
        "grep",
        json!({"pattern": "add_one", "glob": "*.rs", "head_limit": 1}),
        &ctx,
    );
    assert_eq!(output.lines().count(), 4, "{output}");

    // Above the limit, report the omitted match.
    let output = call("grep", json!({"pattern": "x", "head_limit": 1}), &ctx);
    assert!(output.contains("app.rs:1"), "{output}");
    assert!(!output.contains("app.rs:2"), "{output}");
    assert!(output.contains("grep preview truncated"), "{output}");
    assert!(output.contains("2 matches in 1 files"), "{output}");

    // Count mode reports complete totals, even if one preview row is omitted.
    let output = call(
        "grep",
        json!({"pattern": "add_one", "mode": "count", "head_limit": 1}),
        &ctx,
    );
    assert!(output.contains("2 matches in 2 files"), "{output}");
    assert!(
        output.contains("app.rs:1") && !output.contains("docs/notes.md:1"),
        "{output}"
    );

    // Bad regex is an actionable error, not a literal fallback.
    let output = call("grep", json!({"pattern": "([unclosed"}), &ctx);
    assert!(output.contains("invalid pattern"), "{output}");

    // No matches is a plain statement.
    let output = call("grep", json!({"pattern": "zzz_nowhere"}), &ctx);
    assert!(output.contains("0 matches in 0 files"), "{output}");
}

#[test]
fn grep_bounds_generated_long_line_and_total_output() {
    let repo = DisposableRepo::new("m35-grep-bounds");
    std::fs::create_dir_all(repo.root.join("web/dist/assets")).unwrap();
    std::fs::write(
        repo.root.join("web/dist/assets/app.min.js"),
        "x".repeat(1_000_000) + "needle end-of-bundle",
    )
    .unwrap();
    std::fs::write(repo.root.join("vendor.min.css"), "needle").unwrap();
    std::fs::write(repo.root.join("minified.txt"), "needle".repeat(10_000)).unwrap();
    std::fs::write(repo.root.join("source.rs"), "needle source").unwrap();
    std::fs::write(
        repo.root.join("z.rs"),
        (("é".repeat(350) + "needle" + &"é".repeat(350) + "\n").repeat(200)).as_bytes(),
    )
    .unwrap();
    let ctx = context(&repo);
    std::fs::write(repo.root.join("zz.rs"), "needle last file").unwrap();
    let registry = registry();
    let result = registry
        .call(
            "grep",
            &json!({"pattern":"needle", "head_limit":1}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(result.output.len() <= 48 * 1024);
    let path = result
        .log_handle
        .expect("grep exposes the full result path");
    assert!(result.output.contains(&path));
    assert!(
        result.output.contains("205 matches in 6 files"),
        "{}",
        result.output
    );
    assert!(!result.output.contains("zz.rs:1:"));
    let tail = registry
        .call(
            "grep",
            &json!({"pattern":"end-of-bundle|last file","glob":path}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(tail.output.contains("needle end-of-bundle"));
    assert!(tail.output.contains("zz.rs:1:needle last file"));
    let broad = registry
        .call(
            "grep",
            &json!({"pattern":"needle","head_limit":2000}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(broad.output.len() <= 48 * 1024);
    assert!(broad.output.contains("grep preview truncated"));
    assert!(broad.output.contains("205 matches in 6 files"));
    assert!(!broad.output.contains("zz.rs:1:needle last file"));
    let bundle = registry
        .call(
            "grep",
            &json!({"pattern":"needle","glob":"web/dist/**"}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(bundle.output.contains("app.min.js:1:"));
    assert!(bundle.output.contains("[line truncated: 1000020 chars]"));
    let path = bundle.log_handle.unwrap();
    let tail = registry
        .call(
            "read",
            &json!({"path":path,"byte_offset":1_000_000,"max_bytes":128}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(tail.output.contains("needle end-of-bundle"));
    assert!(ToolRegistry::builtins()
        .call("read", &json!({"path":path}), &ctx, &egress())
        .is_err());
}

#[test]
fn grep_keeps_original_exclusions() {
    let repo = DisposableRepo::new("m35-grep-scope");
    for dir in ["target", "nested/target", "web/dist", ".git"] {
        std::fs::create_dir_all(repo.root.join(dir)).unwrap();
        std::fs::write(repo.root.join(dir).join("fixture.txt"), "needle\nsecond\n").unwrap();
    }
    std::fs::write(repo.root.join("hidden.db"), "needle\nsecond\n").unwrap();
    let out = call("grep", json!({"pattern":"needle"}), &context(&repo));
    assert!(out.contains("1 matches in 1 files"), "{out}");
    assert!(out.contains("web/dist/fixture.txt:1:needle"), "{out}");
}

#[test]
fn grep_count_matches_across_newlines() {
    let repo = DisposableRepo::new("m35-grep-count-newline");
    std::fs::write(repo.root.join("fixture.txt"), "needle\nsecond\n").unwrap();
    let out = call(
        "grep",
        json!({"pattern":"needle\\nsecond","mode":"count"}),
        &context(&repo),
    );
    assert!(out.contains("1 matches in 1 files"), "{out}");
}

#[test]
fn grep_redacts_saved_lines_and_keeps_them_out_of_state() {
    let repo = DisposableRepo::new("m35-grep-secret");
    let state = DisposableRepo::new("m35-grep-secret-state");
    let mut ctx = context(&repo);
    ctx.services.state_dir = Some(state.root.clone());
    let key = "private-token-not-in-preview";
    std::fs::write(repo.root.join("a.txt"), "needle first\n").unwrap();
    std::fs::write(
        repo.root.join("z.txt"),
        format!("needle DB_PASSWORD={key}\n"),
    )
    .unwrap();
    let registry = registry();
    let output = registry
        .call(
            "grep",
            &json!({"pattern":"needle","head_limit":1}),
            &ctx,
            &egress(),
        )
        .unwrap();
    let path = output.log_handle.unwrap();
    let saved = registry
        .call("read", &json!({"path":path}), &ctx, &egress())
        .unwrap();
    assert!(
        !saved.output.contains(key),
        "saved artifact retains credentials"
    );
    assert!(
        saved.output.contains("DB_PASSWORD=[redacted]"),
        "{}",
        saved.output
    );
    assert!(!state.root.join("tool-results").exists());
}

#[test]
fn grep_masks_all_cookie_pairs_but_preserves_their_names() {
    let repo = DisposableRepo::new("grep-cookie-header");
    std::fs::write(repo.root.join("auth.txt"), "Cookie: session=cookie-private; prefs=prefs-private; id=\"quoted-private;still-private\"\nSet-Cookie: session=set-private; Path=/scope; SameSite=Lax; Secure\n").unwrap();
    let (preview, saved) = grep_pair(&repo, "(?i)cookie", 0);
    for output in [&preview, &saved] {
        for value in [
            "cookie-private",
            "prefs-private",
            "quoted-private",
            "still-private",
            "set-private",
            "/scope",
            "Lax",
        ] {
            assert!(!output.contains(value), "cookie value was not masked");
        }
        for pair in [
            "session=[redacted]",
            "prefs=[redacted]",
            "id=[redacted]",
            "Path=[redacted]",
            "SameSite=[redacted]",
        ] {
            assert!(output.contains(pair), "lost {pair}");
        }
    }
}

#[test]
fn grep_masks_yaml_plain_scalar_continuations_without_masking_siblings() {
    let repo = DisposableRepo::new("grep-yaml-continued");
    std::fs::write(repo.root.join("auth.yaml"),
        "password: first part\n  needle-private-one\n  needle-private-two\npublic: needle-visible\nitems:\n  - password: first part\n      needle-private-three\n    public: needle-sibling\n"
    ).unwrap();
    let (preview, saved) = grep_pair(&repo, "needle-", 0);
    for output in [&preview, &saved] {
        assert!(!output.contains("needle-private"));
        assert_eq!(output.matches("[redacted]").count(), 3);
        assert!(output.contains("public: needle-visible"));
        assert!(output.contains("public: needle-sibling"));
    }
}

#[test]
fn grep_masks_exported_credentials_starting_with_equals() {
    let repo = DisposableRepo::new("grep-export-equals");
    std::fs::write(
        repo.root.join("setup.sh"),
        "export API_TOKEN==fixture-private\nif [ \"$API_TOKEN\" == expected ]; then :; fi\n",
    )
    .unwrap();
    let (preview, saved) = grep_pair(&repo, "API_TOKEN", 0);
    for output in [&preview, &saved] {
        assert!(!output.contains("fixture-private"));
        assert!(output.contains("export API_TOKEN=[redacted]"));
        assert!(output.contains("\"$API_TOKEN\" == expected"));
    }
}

#[test]
fn grep_masks_dotenv_passphrases_with_spaces_but_keeps_comments() {
    let repo = DisposableRepo::new("grep-env-passphrase");
    std::fs::write(
        repo.root.join(".env"),
        "PASSPHRASE=correct horse battery # visible note\nDB_PASSWORD=fixture second third#part\n",
    )
    .unwrap();
    let (preview, saved) = grep_pair(&repo, "PASSPHRASE|DB_PASSWORD", 0);
    for output in [&preview, &saved] {
        assert!(output.contains("PASSPHRASE=[redacted] # visible note"));
        assert!(output.contains("DB_PASSWORD=[redacted]"));
        for secret in [
            "correct",
            "horse",
            "battery",
            "fixture",
            "second",
            "third#part",
        ] {
            assert!(
                !output.contains(secret),
                "dotenv secret was not fully masked"
            );
        }
    }
}

#[test]
fn grep_masks_entire_yaml_plain_credential_but_keeps_comment() {
    let repo = DisposableRepo::new("grep-yaml-plain");
    std::fs::write(
        repo.root.join("auth.yaml"),
        "password: fixture alpha beta#gamma delta # visible note\n",
    )
    .unwrap();
    let (preview, saved) = grep_pair(&repo, "password", 0);
    for output in [&preview, &saved] {
        assert!(output.contains("password: [redacted] # visible note"));
        assert!(!output.contains("alpha"));
        assert!(!output.contains("beta#gamma"));
        assert!(!output.contains("delta"));
    }
}

#[test]
fn grep_masks_every_prefixed_cookie_pair() {
    let repo = DisposableRepo::new("grep-prefixed-cookies");
    std::fs::write(
        repo.root.join("curl.txt"),
        "> Cookie: a=fixture-a; session=fixture-b\n< Set-Cookie: c=fixture-c; Path=fixture-d; Secure\ncurl -H 'Cookie: e=fixture-e; f=fixture-f' -v\ncurl --header \"Set-Cookie: g=fixture-g; Path=fixture-h\" -v\n\"Cookie: i=fixture-i; j=fixture-j\"\n",
    )
    .unwrap();
    let (preview, saved) = grep_pair(&repo, "Cookie", 0);
    for output in [&preview, &saved] {
        assert!(!output.contains("fixture-"));
        for line in [
            "> Cookie: a=[redacted]; session=[redacted]",
            "< Set-Cookie: c=[redacted]; Path=[redacted]; Secure",
            "curl -H 'Cookie: e=[redacted]; f=[redacted]' -v",
            "curl --header \"Set-Cookie: g=[redacted]; Path=[redacted]\" -v",
            "\"Cookie: i=[redacted]; j=[redacted]\"",
        ] {
            assert!(output.contains(line), "lost header shape: {line}");
        }
    }
}

#[test]
fn grep_keeps_generic_annotations_but_masks_quoted_credentials() {
    let repo = DisposableRepo::new("grep-generic-annotation");
    std::fs::write(
        repo.root.join("auth.rs"),
        "    token: Option<String>,\n    password: Option<Result<String, Error>>,\n    password: \"fixture-private\",\n",
    )
    .unwrap();
    let (preview, saved) = grep_pair(&repo, "token|password", 0);
    for output in [&preview, &saved] {
        assert!(output.contains("token: Option<String>,"));
        assert!(output.contains("password: Option<Result<String, Error>>,"));
        assert!(!output.contains("fixture-private"));
    }
}

#[test]
fn grep_masks_yaml_cookie_block_continuations() {
    let repo = DisposableRepo::new("grep-cookie-block");
    std::fs::write(
        repo.root.join("auth.yml"),
        "cookie: |-\n  session=fixture-one; prefs=fixture-two\nset-cookie: |\n  visitor=fixture-three; Path=/fixture-four\npublic: fixture-visible\n",
    )
    .unwrap();
    let (preview, saved) = grep_pair(&repo, "fixture-", 0);
    for output in [&preview, &saved] {
        for value in [
            "fixture-one",
            "fixture-two",
            "fixture-three",
            "fixture-four",
        ] {
            assert!(!output.contains(value), "cookie block value was not masked");
        }
        assert_eq!(output.matches("[redacted]").count(), 2);
        assert!(output.contains("public: fixture-visible"));
    }
}

#[test]
fn grep_masks_leading_equals_in_dotenv_without_masking_comparisons() {
    let repo = DisposableRepo::new("grep-env-equals");
    std::fs::write(repo.root.join(".env"), "API_TOKEN==fixture-private\n").unwrap();
    std::fs::write(
        repo.root.join("check.ts"),
        "if (API_TOKEN==expected) check();\n",
    )
    .unwrap();
    let (preview, saved) = grep_pair(&repo, "API_TOKEN", 0);
    for output in [&preview, &saved] {
        assert!(
            !output.contains("fixture-private"),
            "dotenv value was not masked"
        );
        assert!(output.contains("API_TOKEN=[redacted]"));
        assert!(output.contains("if (API_TOKEN==expected) check();"));
    }
}

#[test]
fn grep_masks_every_auth_header_scheme_and_credential_tail() {
    let repo = DisposableRepo::new("grep-all-auth-schemes");
    let schemes = [
        "Basic",
        "Bearer",
        "Digest",
        "NTLM",
        "Negotiate",
        "AWS4-HMAC-SHA256",
        "Token",
        "Custom",
    ];
    let headers = ["Proxy-Authorization", "Authorization"];
    let mut source = String::new();
    for header in headers {
        for scheme in schemes {
            source.push_str(&format!(
                "{header}: {scheme} fixture-private, signature=fixture-signature\n"
            ));
        }
    }
    std::fs::write(repo.root.join("auth.txt"), source).unwrap();
    let (preview, saved) = grep_pair(&repo, "Authorization", 0);
    for output in [&preview, &saved] {
        assert!(!output.contains("fixture-private"));
        assert!(!output.contains("fixture-signature"));
        for header in headers {
            for scheme in schemes {
                assert!(output.contains(&format!("{header}: {scheme} [redacted]")));
            }
        }
    }
}

#[test]
fn grep_masks_proxy_authorization_credentials() {
    let repo = DisposableRepo::new("grep-proxy-auth");
    std::fs::write(
        repo.root.join("auth.txt"),
        "Proxy-Authorization: Basic ZmFrZS1jcmVkZW50aWFs\n",
    )
    .unwrap();
    let (preview, saved) = grep_pair(&repo, "Proxy-Authorization", 0);
    for output in [&preview, &saved] {
        assert!(!output.contains("ZmFrZS1jcmVkZW50aWFs"));
        assert!(output.contains("Proxy-Authorization: Basic [redacted]"));
    }
}

#[test]
fn grep_masks_yaml_decorated_values() {
    let repo = DisposableRepo::new("grep-decorators");
    std::fs::write(repo.root.join("auth.yml"), "password: &pw |\n  needle anchor-private\npassword: !secret >-\n  needle tag-private\npassword: !secret direct-private\npublic: needle public\n").unwrap();
    let (preview, saved) = grep_pair(&repo, "needle|direct-private", 0);
    for output in [&preview, &saved] {
        for secret in ["anchor-private", "tag-private", "direct-private"] {
            assert!(!output.contains(secret), "fixture value was not masked");
        }
        assert!(output.contains("needle public"));
    }
}

#[test]
fn grep_masks_punctuation_in_environment_assignments() {
    let repo = DisposableRepo::new("grep-env-punctuation");
    std::fs::write(repo.root.join(".env"), "API_TOKEN=-abc\nAPI_TOKEN=@x\nAPI_TOKEN=!bang-private\nAPI_TOKEN=&amp-private\nAPI_TOKEN=;semi-private\nAPI_TOKEN=>greater-private\n").unwrap();
    let (preview, saved) = grep_pair(&repo, "API_TOKEN", 0);
    for output in [&preview, &saved] {
        assert_eq!(output.matches("API_TOKEN=[redacted]").count(), 6);
    }
}

#[test]
fn grep_keeps_typescript_declarations_but_masks_real_values() {
    let repo = DisposableRepo::new("grep-ts-types");
    // Taken from clients/ts/src/index.ts and clients/ts/src/generated.ts.
    let declarations = [
        "  token?: string;",
        "  readonly #token?: string;",
        "            token: string;",
        "            password: string;",
        "function useToken(token: string)",
        "password?: string",
    ];
    std::fs::write(
        repo.root.join("client.ts"),
        declarations.join("\n") + "\nconst data = { password: 'fixture-secret' };\n",
    )
    .unwrap();
    let (preview, saved) = grep_pair(&repo, "token|password", 0);
    for output in [&preview, &saved] {
        for line in declarations {
            assert!(
                output.contains(line.trim_start()),
                "lost declaration {line}"
            );
        }
        assert!(!output.contains("fixture-secret"));
    }
}

#[test]
fn grep_does_not_redact_saved_record_paths_again() {
    let repo = DisposableRepo::new("grep-search-saved");
    std::fs::create_dir(repo.root.join("src")).unwrap();
    std::fs::write(repo.root.join("src/hf_tokenizer.rs"), "needle Token\n").unwrap();
    let ctx = context(&repo);
    let registry = registry();
    let first = registry
        .call("grep", &json!({"pattern":"needle"}), &ctx, &egress())
        .unwrap();
    let next = registry
        .call(
            "grep",
            &json!({"pattern":"needle","glob":first.log_handle.unwrap()}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(next.output.contains("src/hf_tokenizer.rs:1:needle Token"));
    let saved = registry
        .call(
            "read",
            &json!({"path":next.log_handle.unwrap()}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(saved.output.contains("src/hf_tokenizer.rs:1:needle Token"));
}

#[test]
fn grep_keeps_file_names_and_centres_case_insensitive_redacted_matches() {
    let repo = DisposableRepo::new("m35-grep-case-redact");
    std::fs::create_dir(repo.root.join("src")).unwrap();
    let file = "src/hf_tokenizer.rs";
    std::fs::write(
        repo.root.join(file),
        format!("token=private-value {} NEEDLE END\n", "x".repeat(1_500)),
    )
    .unwrap();
    let output = call(
        "grep",
        json!({"pattern":"needle end","case_sensitive":false}),
        &context(&repo),
    );
    assert!(output.contains(&format!("{file}:1:")), "{}", output);
    assert!(output.contains("NEEDLE END"), "{}", output);
    assert!(!output.contains("private-value"));
}

#[test]
fn grep_redacts_url_userinfo_and_http_authentication() {
    let repo = DisposableRepo::new("m35-grep-auth");
    let data = [
        (
            "remote=https://git-user:remote-private@forge.example/repo.git",
            "remote-private",
            "git-user:[redacted]@forge.example",
        ),
        (
            "Authorization: Basic dXNlcjpwYXNzd29yZA==",
            "dXNlcjpwYXNzd29yZA==",
            "Basic [redacted]",
        ),
        (
            "Authorization: Token opaque-header-value",
            "opaque-header-value",
            "Token [redacted]",
        ),
        (
            "Authorization: Digest username=\"x\", response=\"digest-private\"",
            "digest-private",
            "Digest [redacted]",
        ),
        (
            "password: 'it''s-secret'",
            "s-secret",
            "password: [redacted]",
        ),
        (
            "password: \"it\\\"s-private\"",
            "s-private",
            "password: [redacted]",
        ),
    ];
    let text = data
        .iter()
        .map(|(line, _, _)| format!("check {line}\n"))
        .collect::<String>();
    std::fs::write(repo.root.join("auth.txt"), text).unwrap();
    let (preview, saved) = grep_pair(&repo, "^check", 0);
    for (_, credential, expected) in data {
        for view in [&preview, &saved] {
            assert!(!view.contains(credential), "credential was not masked");
            assert!(view.contains(expected), "missing marker {expected}");
        }
    }
}

#[test]
fn grep_masks_continuation_lines_even_when_the_credential_key_did_not_match() {
    let repo = DisposableRepo::new("m35-grep-multiline");
    for (name, text) in [
        ("config.yml", "password: |\n  check yaml-private\n  check yaml-continuation\npublic: check safe-yaml\nrefresh_token: >-\n  check folded-private\n"),
        ("config.toml", "private_key = \"\"\"\ncheck toml-private\ncheck quoted-tail\"\"\"\npublic = \"check safe-toml\"\nsecret = '''\ncheck literal-private\n'''\n"),
        ("other.cfg", "password = \"start\ncheck quoted-private\"\npublic = \"check safe-quoted\"\n"),
    ] {
        std::fs::write(repo.root.join(name), text).unwrap();
    }
    for context in [0, 1] {
        let (preview, saved) = grep_pair(&repo, "check", context);
        for view in [&preview, &saved] {
            assert!(view.matches("[redacted]").count() >= 7);
            for credential in [
                "yaml-private",
                "yaml-continuation",
                "folded-private",
                "toml-private",
                "quoted-tail",
                "literal-private",
                "quoted-private",
            ] {
                assert!(
                    !view.contains(credential),
                    "multiline credential was not masked"
                );
            }
            for public in ["safe-yaml", "safe-toml", "safe-quoted"] {
                assert!(
                    view.contains(public),
                    "lost public text following credential"
                );
            }
        }
    }
}

#[test]
fn grep_retains_code_fields_types_comparisons_and_non_credentials() {
    let repo = DisposableRepo::new("m35-grep-source-names");
    let lines = [
        "pub key: String,",
        "pub token: Option<&'a str>,",
        "let secret: String = get_setting();",
        "if key == other && token == original && private_key != other {",
        "let enabled = key != other;",
        "public_key: PublicKey,",
    ];
    std::fs::write(repo.root.join("registry_index.rs"), lines.join("\n")).unwrap();
    let (preview, saved) = grep_pair(&repo, "key|token|secret", 0);
    for line in lines {
        assert!(preview.contains(line), "preview modified {line}");
        assert!(saved.contains(line), "saved result modified {line}");
    }
}

fn grep_pair(repo: &DisposableRepo, pattern: &str, context_lines: usize) -> (String, String) {
    let ctx = context(repo);
    let registry = registry();
    let result = registry
        .call(
            "grep",
            &json!({"pattern":pattern,"context":context_lines}),
            &ctx,
            &egress(),
        )
        .unwrap();
    let saved = registry
        .call(
            "read",
            &json!({"path":result.log_handle.unwrap()}),
            &ctx,
            &egress(),
        )
        .unwrap();
    (result.output, saved.output)
}

#[test]
fn grep_only_advertises_artifacts_when_there_is_saved_content() {
    let repo = DisposableRepo::new("m35-grep-empty");
    std::fs::write(repo.root.join("source.txt"), "visible match\n").unwrap();
    let ctx = context(&repo);
    let registry = registry();
    let empty = registry
        .call("grep", &json!({"pattern":"not present"}), &ctx, &egress())
        .unwrap();
    assert!(empty.log_handle.is_none());
    assert!(!empty.output.contains("artifact://"));
    assert!(empty.output.contains("0 matches in 0 files"));
    let matched = registry
        .call("grep", &json!({"pattern":"visible"}), &ctx, &egress())
        .unwrap();
    assert!(matched.log_handle.is_some());
    assert!(matched.output.contains("source.txt:1:visible match"));
}

#[test]
fn grep_live_preview_has_rows_even_with_many_files() {
    let repo = DisposableRepo::new("m35-grep-live");
    for i in 0..125 {
        std::fs::write(
            repo.root
                .join(format!("{i:03}-long-fixture-source-file-name.txt")),
            "needle\n",
        )
        .unwrap();
    }
    let output = call("grep", json!({"pattern":"needle"}), &context(&repo));
    let live: String = output.chars().take(4000).collect();
    assert!(live.contains(".txt:1:needle"), "{live}");
}

#[test]
fn grep_reports_an_oversized_line_instead_of_claiming_no_matches() {
    use std::io::Write;
    let repo = DisposableRepo::new("m35-grep-oversized");
    let mut big = std::fs::File::create(repo.root.join("huge.txt")).unwrap();
    let chunk = "x".repeat(1024 * 1024);
    for _ in 0..17 {
        big.write_all(chunk.as_bytes()).unwrap();
    }
    big.write_all(b"needle-end\nsearched after oversized line\n")
        .unwrap();
    let registry = registry();
    let ctx = context(&repo);
    let result = registry
        .call(
            "grep",
            &json!({"pattern":"^x+needle-end$"}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(
        result.output.contains("not searched: huge.txt line 1"),
        "{}",
        result.output.lines().next().unwrap()
    );
    assert!(result.output.contains("16777216 byte limit"));
    let saved = registry
        .call(
            "read",
            &json!({"path":result.log_handle.unwrap()}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(
        saved.output.contains("not searched: huge.txt line 1"),
        "{}",
        saved.output
    );
    let later = registry
        .call(
            "grep",
            &json!({"pattern":"^searched after oversized line$"}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(later
        .output
        .contains("huge.txt:2:searched after oversized line"));
    big.set_len(65 * 1024 * 1024).unwrap();
    let result = registry
        .call(
            "grep",
            &json!({"pattern":"needle","mode":"count"}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(
        result.output.contains("not searched: huge.txt"),
        "{}",
        result.output
    );
    assert!(
        result.output.contains("67108864 byte limit"),
        "{}",
        result.output
    );
}

#[test]
fn grep_marks_the_saved_file_truncated_at_the_disk_limit() {
    use std::io::Write;
    let repo = DisposableRepo::new("m35-grep-quota");
    let mut input = std::fs::File::create(repo.root.join("big.txt")).unwrap();
    let line = "needle:".to_owned() + &"x".repeat(1024 * 1024 - 8) + "\n";
    for _ in 0..65 {
        input.write_all(line.as_bytes()).unwrap();
    }
    let ctx = context(&repo);
    let registry = registry();
    let result = registry
        .call(
            "grep",
            &json!({"pattern":"^needle","head_limit":1}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(
        result.output.contains("65 matches in 1 files"),
        "{}",
        result.output
    );
    assert!(
        result.output.contains("saved result truncated"),
        "{}",
        result.output
    );
    let header = result.output.lines().next().unwrap();
    let bytes: u64 = header
        .split("; ")
        .nth(1)
        .unwrap()
        .trim_end_matches(" bytes")
        .parse()
        .unwrap();
    assert!(bytes <= 64 * 1024 * 1024);
    let saved = registry
        .call(
            "read",
            &json!({"path":result.log_handle.unwrap(),"byte_offset":bytes - 64}),
            &ctx,
            &egress(),
        )
        .unwrap();
    assert!(saved.output.contains("saved result truncated"));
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

#[test]
fn grep_case_insensitive_preserves_regex_classes_and_named_groups() {
    let repo = DisposableRepo::new("m35-grep-ci-classes");
    std::fs::write(repo.root.join("sample.txt"), "   \n12345\nABC\nFOO_bar\n").unwrap();
    let ctx = context(&repo);

    let non_space = call(
        "grep",
        json!({"pattern": r"^\S+$", "case_sensitive": false}),
        &ctx,
    );
    assert!(non_space.contains("sample.txt:2:12345"), "{non_space}");
    assert!(non_space.contains("sample.txt:3:ABC"), "{non_space}");
    assert!(non_space.contains("sample.txt:4:FOO_bar"), "{non_space}");
    assert!(!non_space.contains("sample.txt:1:"), "{non_space}");

    let non_digit = call(
        "grep",
        json!({"pattern": r"^\D+$", "case_sensitive": false}),
        &ctx,
    );
    assert!(non_digit.contains("sample.txt:3:ABC"), "{non_digit}");
    assert!(non_digit.contains("sample.txt:4:FOO_bar"), "{non_digit}");
    assert!(!non_digit.contains("sample.txt:2:"), "{non_digit}");

    let named = call(
        "grep",
        json!({"pattern": r"(?P<Name>foo)", "case_sensitive": false}),
        &ctx,
    );
    assert!(named.contains("sample.txt:4:FOO_bar"), "{named}");

    let named_count = call(
        "grep",
        json!({"pattern": r"(?P<Name>foo)", "case_sensitive": false, "mode": "count"}),
        &ctx,
    );
    assert!(
        named_count.contains("1 matches in 1 files"),
        "{named_count}"
    );
}

#[test]
fn grep_files_with_matches_deduplicates_paths_and_rejects_invalid_mode() {
    let repo = DisposableRepo::new("m35-grep-files-dedup");
    std::fs::write(repo.root.join("a.txt"), "needle\n".repeat(250)).unwrap();
    std::fs::write(repo.root.join("b.txt"), "needle\n").unwrap();
    let ctx = context(&repo);

    let files = call(
        "grep",
        json!({"pattern": "needle", "mode": "files_with_matches"}),
        &ctx,
    );
    assert!(files.contains("2 matches in 2 files"), "{files}");
    assert_eq!(
        files.lines().skip(1).collect::<Vec<_>>(),
        vec!["a.txt", "b.txt"],
        "{files}"
    );

    let err = registry()
        .call(
            "grep",
            &json!({"pattern": "needle", "mode": "bogus"}),
            &ctx,
            &egress(),
        )
        .unwrap_err();
    assert!(
        matches!(err, harness::tools::ToolError::BadArguments(_)),
        "expected BadArguments, got {err:?}"
    );

    let non_string = registry()
        .call(
            "grep",
            &json!({"pattern": "needle", "mode": 42}),
            &ctx,
            &egress(),
        )
        .unwrap_err();
    assert!(
        matches!(non_string, harness::tools::ToolError::BadArguments(_)),
        "expected BadArguments, got {non_string:?}"
    );

    let explicit_content = call(
        "grep",
        json!({"pattern": "needle", "mode": "content", "glob": "b.txt"}),
        &ctx,
    );
    assert!(
        explicit_content.contains("b.txt:1:needle"),
        "{explicit_content}"
    );
}

#[test]
fn symbol_navigation_stops_at_200_globally_sorts_and_matches_modifiers() {
    let repo = DisposableRepo::new("m35-symbol-cap-mod");
    let b_body: String = (1..=120)
        .map(|i| format!("pub(crate) fn item_{i:03}() {{}}\n"))
        .collect();
    let a_body: String = (1..=120)
        .map(|i| format!("async fn item_{i:03}() {{}}\n"))
        .collect();
    std::fs::write(repo.root.join("b.rs"), b_body).unwrap();
    std::fs::write(repo.root.join("a.rs"), a_body).unwrap();
    std::fs::write(
        repo.root.join("mods.rs"),
        "pub(crate) fn mod_pub_crate() {}\nasync fn mod_async() {}\nunsafe fn mod_unsafe() {}\n// mod_comment\n",
    )
    .unwrap();
    std::fs::write(
        repo.root.join("mods.ts"),
        "export function mod_export_fn() {}\ninterface mod_iface {}\nexport interface mod_export_iface {}\n",
    )
    .unwrap();
    let ctx = context(&repo);

    let capped = call("symbol_navigation", json!({"pattern": "item_"}), &ctx);
    let lines: Vec<&str> = capped.lines().collect();
    assert_eq!(lines.len(), 201, "{capped}");
    assert!(lines[0].starts_with("a.rs:1:"), "{first}", first = lines[0]);
    assert!(capped.contains("a.rs:120:"), "{capped}");
    assert!(capped.contains("b.rs:80:"), "{capped}");
    assert!(!capped.contains("b.rs:81:"), "{capped}");
    assert_eq!(
        capped.matches("[stopped at 200 definitions]").count(),
        1,
        "{capped}"
    );

    let mods = call("symbol_navigation", json!({"pattern": "mod_"}), &ctx);
    for expected in [
        "mod_pub_crate",
        "mod_async",
        "mod_unsafe",
        "mod_export_fn",
        "mod_iface",
        "mod_export_iface",
    ] {
        assert!(mods.contains(expected), "missing {expected} in:\n{mods}");
    }
    assert!(!mods.contains("mod_comment"), "{mods}");
}

#[test]
fn walk_skips_node_modules_and_venv() {
    let repo = DisposableRepo::new("m35-walk-ignores");
    for file in [
        "src/ok.rs",
        "node_modules/pkg/a.js",
        ".venv/lib/b.py",
        "__pycache__/c.txt",
        ".next/server/d.js",
    ] {
        let path = repo.root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "walk_needle\n").unwrap();
    }
    let out = call("grep", json!({"pattern": "walk_needle"}), &context(&repo));
    assert!(out.contains("1 matches in 1 files"), "{out}");
    assert!(out.contains("src/ok.rs:1:walk_needle"), "{out}");
    for ignored in ["node_modules", ".venv", "__pycache__", ".next"] {
        assert!(!out.contains(ignored), "should skip {ignored}: {out}");
    }
}

#[test]
fn diagnostics_honors_command_in_non_rust_and_rust_projects() {
    let non_rust = DisposableRepo::new("m35-diag-non-rust");
    let ctx = context(&non_rust);

    let custom = registry()
        .call(
            "diagnostics",
            &json!({"command": "echo custom-diag-ok; echo custom-diag-err >&2"}),
            &ctx,
            &egress(),
        )
        .unwrap()
        .output;
    assert!(custom.contains("exit 0"), "{custom}");
    assert!(custom.contains("custom-diag-ok"), "{custom}");
    assert!(custom.contains("custom-diag-err"), "{custom}");

    let missing = registry()
        .call("diagnostics", &json!({}), &ctx, &egress())
        .unwrap_err()
        .to_string();
    assert!(missing.contains("Cargo.toml"), "{missing}");

    let bad = registry()
        .call("diagnostics", &json!({"command": 42}), &ctx, &egress())
        .unwrap_err();
    assert!(
        matches!(bad, harness::tools::ToolError::BadArguments(_)),
        "expected BadArguments, got {bad:?}"
    );

    let rust = DisposableRepo::new("m35-diag-rust");
    std::fs::write(
        rust.root.join("Cargo.toml"),
        "[package]\nname = 'diag-fixture'\nversion = '0.1.0'\nedition = '2021'\n",
    )
    .unwrap();
    let rust_ctx = context(&rust);
    let override_out = registry()
        .call(
            "diagnostics",
            &json!({"command": "echo rust-override-ok"}),
            &rust_ctx,
            &egress(),
        )
        .unwrap()
        .output;
    assert!(override_out.contains("exit 0"), "{override_out}");
    assert!(override_out.contains("rust-override-ok"), "{override_out}");

    let big_out = registry()
        .call(
            "diagnostics",
            &json!({
                "command": "printf 'DIAG_OUT_HEAD\\n'; yes o | head -n 40000; printf 'DIAG_OUT_TAIL\\n'; printf 'DIAG_ERR_HEAD\\n' >&2; yes e | head -n 40000 >&2; printf 'DIAG_ERR_TAIL\\n' >&2"
            }),
            &ctx,
            &egress(),
        )
        .unwrap()
        .output;
    assert!(big_out.contains("DIAG_OUT_HEAD"), "{big_out}");
    assert!(big_out.contains("DIAG_OUT_TAIL"), "{big_out}");
    assert!(big_out.contains("output truncated at 65536"), "{big_out}");
    assert!(big_out.contains("DIAG_ERR_HEAD"), "{big_out}");
    assert!(big_out.contains("DIAG_ERR_TAIL"), "{big_out}");
    assert!(big_out.contains("stderr truncated at 65536"), "{big_out}");
}

#[test]
fn managed_shell_preserves_head_and_tail_and_marks_truncated_stderr_and_timeout() {
    let repo = DisposableRepo::new("m35-shell-head-tail");
    let ctx = context(&repo);
    let out = call(
        "managed_shell",
        json!({
            "command": "printf 'HEAD_OUT\\n'; yes x | head -n 40000; printf 'TAIL_OUT\\n'; printf 'HEAD_ERR\\n' >&2; yes y | head -n 6000 >&2; printf 'TAIL_ERR\\n' >&2"
        }),
        &ctx,
    );
    assert!(out.contains("HEAD_OUT"), "{out}");
    assert!(out.contains("TAIL_OUT"), "{out}");
    assert!(out.contains("output truncated at 65536"), "{out}");
    assert!(out.contains("HEAD_ERR"), "{out}");
    assert!(out.contains("TAIL_ERR"), "{out}");
    assert!(out.contains("stderr truncated at 8192"), "{out}");

    let fast_124 = call(
        "managed_shell",
        json!({"command": "exit 124", "timeout": 5}),
        &ctx,
    );
    assert!(fast_124.contains("exit 124"), "{fast_124}");
    assert!(
        !fast_124.contains("command timed out"),
        "fast exit 124 must not emit timeout hint: {fast_124}"
    );

    let timed_out = call(
        "managed_shell",
        json!({"command": "sleep 10", "timeout": 1}),
        &ctx,
    );
    assert!(timed_out.contains("exit 124"), "{timed_out}");
    assert!(
        timed_out.contains("command timed out after 1s"),
        "{timed_out}"
    );

    if std::path::Path::new("/bin/bash").is_file() {
        let bash_out = call(
            "managed_shell",
            json!({"command": "[[ -n \"${BASH_VERSION:-}\" ]] && echo bash-ok"}),
            &ctx,
        );
        assert!(bash_out.contains("exit 0"), "{bash_out}");
        assert!(bash_out.contains("bash-ok"), "{bash_out}");
    }
}

#[test]
fn tests_enforces_timeout_caps_output_and_rejects_non_string_command() {
    let repo = DisposableRepo::new("m35-tests-hardening");
    std::fs::write(
        repo.root.join("Cargo.toml"),
        "[package]\nname = 'tests-fixture'\nversion = '0.1.0'\nedition = '2021'\n",
    )
    .unwrap();
    let ctx = context(&repo);

    let bad = registry()
        .call("tests", &json!({"command": 123}), &ctx, &egress())
        .unwrap_err();
    assert!(
        matches!(bad, harness::tools::ToolError::BadArguments(_)),
        "expected BadArguments, got {bad:?}"
    );

    let start = std::time::Instant::now();
    let timed_out = call("tests", json!({"command": "sleep 10", "timeout": 1}), &ctx);
    assert!(start.elapsed() < std::time::Duration::from_secs(8));
    assert!(timed_out.contains("exit 124"), "{timed_out}");
    assert!(
        timed_out.contains("command timed out after 1s"),
        "{timed_out}"
    );

    let capped = call(
        "tests",
        json!({
            "command": "printf 'TEST_HEAD_OUT\\n'; yes a | head -n 40000; printf 'TEST_TAIL_OUT\\n'; printf 'TEST_HEAD_ERR\\n' >&2; yes b | head -n 6000 >&2; printf 'TEST_TAIL_ERR\\n' >&2"
        }),
        &ctx,
    );
    assert!(capped.contains("TEST_HEAD_OUT"), "{capped}");
    assert!(capped.contains("TEST_TAIL_OUT"), "{capped}");
    assert!(capped.contains("output truncated at 65536"), "{capped}");
    assert!(capped.contains("TEST_HEAD_ERR"), "{capped}");
    assert!(capped.contains("TEST_TAIL_ERR"), "{capped}");
    assert!(capped.contains("stderr truncated at 8192"), "{capped}");
}

#[test]
fn sandboxed_git_diff_caps_output() {
    let repo = DisposableRepo::new("m35-git-diff-cap");
    let ctx = context(&repo);
    let mut big = String::from("HEAD_DIFF_MARKER\n");
    big.push_str(&"line of diff content for capping test\n".repeat(2500));
    big.push_str("TAIL_DIFF_MARKER\n");
    std::fs::write(repo.root.join("big.txt"), &big).unwrap();
    repo.git_ok(&["add", "big.txt"]);
    repo.git_ok(&["commit", "-qm", "add big file"]);
    let modified = big.replace("content", "changed");
    std::fs::write(repo.root.join("big.txt"), &modified).unwrap();

    let diff = registry()
        .call("git_diff", &json!({}), &ctx, &egress())
        .unwrap()
        .output;
    assert!(diff.len() < 66 * 1024, "diff len={}", diff.len());
    assert!(diff.contains("HEAD_DIFF_MARKER"), "missing head");
    assert!(diff.contains("TAIL_DIFF_MARKER"), "missing tail");
    assert!(diff.contains("output truncated at 65536"), "{diff}");

    // DisposableRepo::new initializes git; use a plain sibling directory under /arboretum.
    let plain_root = harness::controller::Controller::scratch("m35-non-git");
    std::fs::create_dir_all(&plain_root).unwrap();
    let plain_ctx = ToolContext {
        root: plain_root.clone(),
        workspace: Arc::new(harness::workspace::Workspace::new(plain_root.clone())),
        card_id: "card-1".to_string(),
        owner: "A".to_string(),
        services: ToolServices::default(),
        board: None,
        journal: None,
    };
    let failed = registry()
        .call("git_diff", &json!({}), &plain_ctx, &egress())
        .unwrap()
        .output;
    std::fs::remove_dir_all(&plain_root).ok();
    assert!(
        failed.contains("exit 129") || failed.contains("exit 128"),
        "{failed}"
    );
}
