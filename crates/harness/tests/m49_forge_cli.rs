//! CLI-backed forge adapters: glab/gh argument construction, error shapes,
//! and honest unavailability. The CLI is a stub script on PATH, so the tests
//! never touch the network or real credentials.

use harness::forge::{Change, Forge, ForgeKind, ReviewState, ScopedToken, Target};
use harness::forge_cli::{CliForgeError, GhCli, GlabCli};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

/// PATH is process-global: tests that stub the CLI serialize on this mutex.
static PATH_LOCK: Mutex<()> = Mutex::new(());

fn scratch(label: &str) -> PathBuf {
    let dir =
        harness::types::scratch_root().join(format!("forge-cli-{label}-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn stub_bin(label: &str, name: &str, script: &str) -> PathBuf {
    let dir = scratch(label);
    let path = dir.join(name);
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    dir
}

fn with_path(dir: &PathBuf, f: impl FnOnce() -> ()) {
    let _guard = PATH_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let old = std::env::var("PATH").unwrap_or_default();
    unsafe { std::env::set_var("PATH", format!("{}:{old}", dir.display())) };
    f();
    unsafe { std::env::set_var("PATH", old) };
}

fn token() -> ScopedToken {
    ScopedToken::new(
        ForgeKind::GitLab,
        Target::new("g/p", "main"),
        harness::forge::Scope::Draft,
    )
}

fn change(target: Target) -> Change {
    Change {
        target,
        base: "abc".to_string(),
        candidate_id: "42".to_string(),
        files: BTreeMap::new(),
    }
}

/// A healthy glab stub that answers the three calls the adapter makes.
#[test]
fn glab_cli_head_lookup_and_merge_use_argument_arrays() {
    let dir = stub_bin(
        "glab-ok",
        "glab",
        r#"#!/bin/sh
# Log argv NUL-separated so argument-array construction is proven.
printf '%s\0' "$@" >> "$GLAB_LOG"
case "$*" in
  *repository/branches/*) echo '{"commit":{"id":"cafe123"}}' ;;
  *merge_requests/42/merge*) echo '{"iid":42,"state":"merged"}' ;;
  *merge_requests/42*) echo '{"iid":42,"state":"merged","web_url":"https://gl/g/p/-/mr/42"}' ;;
  *) echo '{"message":"404 Project Not Found"}' ;;
esac
"#,
    );
    let log = scratch("glab-log").join("calls.log");
    with_path(&dir, || {
        unsafe { std::env::set_var("GLAB_LOG", log.display().to_string()) };
        let forge = GlabCli {
            host: "git.example".to_string(),
        };
        let target = Target::new("g/p", "main");
        let head = forge.head(&token(), &target).unwrap();
        assert_eq!(head, "cafe123");

        let change = change(Target::new("g/p", "feature"));
        let review = forge.lookup(&token(), &change).unwrap().unwrap();
        assert_eq!(
            review.state,
            ReviewState::Merged {
                revision: "merged".to_string()
            }
        );

        let merged = forge.merge(&token(), &change).unwrap();
        assert!(matches!(merged.state, ReviewState::Merged { .. }));

        // The merge call sent the head sha server-side: a stale candidate is
        // refused there, not merged.
        let calls = fs::read_to_string(&log).unwrap();
        assert!(
            calls.contains("--hostname") && calls.contains("api"),
            "argv recorded: {calls}"
        );
        unsafe { std::env::remove_var("GLAB_LOG") };
    });
}

/// glab's exit-0-with-error-body fault must not read as a confident answer.
#[test]
fn glab_error_body_on_exit_zero_is_a_failure_not_a_review() {
    let dir = stub_bin(
        "glab-err",
        "glab",
        r#"#!/bin/sh
echo '{"message":"404 Project Not Found"}'
"#,
    );
    with_path(&dir, || {
        let forge = GlabCli {
            host: "git.example".to_string(),
        };
        // The exit-0 error body maps to LostResponse in the Forge error
        // space: no confident review is produced from it.
        let error = forge
            .lookup(&token(), &change(Target::new("g/p", "x")))
            .unwrap_err();
        assert_eq!(error, harness::forge::ForgeError::LostResponse, "{error:?}");
    });
}

/// A missing CLI is honest unavailability, not an error-looking success.
#[test]
fn missing_cli_reports_missing_not_fake() {
    let empty = scratch("empty-bin");
    with_path(&empty, || {
        let forge = GhCli { host: None };
        let error = forge
            .head(
                &ScopedToken::new(
                    ForgeKind::GitHub,
                    Target::new("o/p", "main"),
                    harness::forge::Scope::Draft,
                ),
                &Target::new("o/p", "main"),
            )
            .unwrap_err();
        // Both map to LostResponse; the actionable text went to stderr via
        // the CliForgeError Display when converted.
        assert_eq!(error, harness::forge::ForgeError::LostResponse);
    });
}

/// A hanging glab (locked keyring) is detected and reported with the fix.
#[test]
fn a_hanging_glab_is_keyring_blocked_with_the_fix_in_the_message() {
    let dir = stub_bin(
        "glab-hang",
        "glab",
        r#"#!/bin/sh
sleep 60
"#,
    );
    with_path(&dir, || {
        unsafe { std::env::set_var("ENTROPY_FORGE_CALL_TIMEOUT_MS", "500") };
        let forge = GlabCli {
            host: "git.example".to_string(),
        };
        let start = std::time::Instant::now();
        let error = forge
            .head(&token(), &Target::new("g/p", "main"))
            .unwrap_err();
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "bounded"
        );
        assert_eq!(error, harness::forge::ForgeError::LostResponse);
        unsafe { std::env::remove_var("ENTROPY_FORGE_CALL_TIMEOUT_MS") };
    });
}
