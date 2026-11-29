use harness::execution::{Isolation, ManagedProcess};
use harness::fixture::DisposableRepo;
use harness::workspace::Workspace;
use std::fs;
use std::path::Path;

#[test]
fn confined_process_detects_and_reverts_nested_writes() {
    let repo = DisposableRepo::new("m10-recursive");
    let ws = Workspace::new(repo.root.clone());
    fs::create_dir(repo.root.join("src")).unwrap();
    fs::write(repo.root.join("src/denied"), "original").unwrap();
    fs::write(repo.root.join("src/deleted"), "keep").unwrap();

    let outcome = ManagedProcess::new(&ws, "card", "owner")
        .run(
            "sh",
            &[
                "-c",
                "printf changed > src/denied; printf new > src/new; rm src/deleted",
            ],
        )
        .unwrap();

    assert_eq!(
        outcome.denied_paths,
        ["src/deleted", "src/denied", "src/new"]
    );
    assert_eq!(repo.read("src/deleted"), "keep");
    assert_eq!(repo.read("src/denied"), "original");
    assert!(!repo.root.join("src/new").exists());
}

#[test]
fn bubblewrap_blocks_unclaimed_writes_before_they_happen() {
    let repo = DisposableRepo::new("m10-bubblewrap");
    let ws = Workspace::new(repo.root.clone());
    ws.claim("app.rs", "owner").unwrap();
    let parser = repo.read("parser.rs");

    let result = ManagedProcess::new(&ws, "card", "owner")
        .allow_path("app.rs")
        .with_isolation(Isolation::Bubblewrap)
        .run(
            "sh",
            &[
                "-c",
                "if (printf bypass > parser.rs) || (printf bypass > new); then exit 1; fi; \
                 printf '// confined\\n' >> app.rs",
            ],
        );

    if !Path::new("/usr/bin/bwrap").exists() {
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("bwrap unavailable"));
        return;
    }
    let outcome = result.unwrap();
    assert_eq!(outcome.exit_status, 0, "{}", outcome.stderr);
    assert_eq!(outcome.applied_paths, ["app.rs"]);
    assert!(outcome.denied_paths.is_empty());
    assert!(repo.read("app.rs").contains("// confined"));
    assert_eq!(repo.read("parser.rs"), parser);
    assert!(!repo.root.join("new").exists());
}
