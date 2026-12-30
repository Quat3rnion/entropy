/// Regression coverage for the private `web/node_modules` seed that trusted
/// linked worker commands receive before their workspace snapshot: a pinned
/// project, a linked worker worktree, and matching operator inputs.
use super::{Mode, Sandbox};
use crate::fixture::DisposableRepo;
use crate::types::scratch_root;
use std::os::unix::fs::{symlink, MetadataExt};
use std::path::{Path, PathBuf};
use uuid::Uuid;

const MANIFEST: &str = "{\n  \"name\": \"web-app\",\n  \"private\": true\n}\n";
const LOCK: &str = "{\n  \"lockfileVersion\": 3,\n  \"name\": \"web-app\"\n}\n";
const DEPENDENCY: &str = "seeded dependency bytes\n";

struct Fixture {
    /// Controller state and the pinned project: never read back, kept
    /// alive only for their drop cleanup. The worktree is what is seeded.
    _state: DisposableRepo,
    _project: DisposableRepo,
    inputs: DisposableRepo,
    worktree: PathBuf,
    sandbox: Sandbox,
}

impl Fixture {
    fn seed(&self) -> Result<(), String> {
        self.sandbox.seed_web_modules(&self.worktree)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.worktree).ok();
    }
}

fn fixture() -> Fixture {
    let state = DisposableRepo::new("web-seed-state");
    let project = DisposableRepo::new("web-seed-project");
    project.write("web/package.json", MANIFEST);
    project.write("web/package-lock.json", LOCK);
    project.git(&["add", "web"]);
    project.git(&["commit", "-q", "-m", "web manifests"]);
    let pinned = project.root.canonicalize().unwrap();
    state.write(
        "trusted-worktrees.json",
        &serde_json::json!({"trusted": pinned}).to_string(),
    );

    let inputs = DisposableRepo::new("web-seed-inputs");
    inputs.write("web/package.json", MANIFEST);
    inputs.write("web/package-lock.json", LOCK);
    inputs.write("web/node_modules/pkg/index.js", DEPENDENCY);
    std::fs::create_dir_all(inputs.path("web/node_modules/.bin")).unwrap();
    symlink("../pkg/index.js", inputs.path("web/node_modules/.bin/tool")).unwrap();

    let worktree = scratch_root().join(format!("web-seed-worker-{}", Uuid::new_v4()));
    let added = project.git(&[
        "worktree",
        "add",
        "--detach",
        worktree.to_str().unwrap(),
        "HEAD",
    ]);
    assert!(
        added.status.success(),
        "worktree add: {}",
        String::from_utf8_lossy(&added.stderr)
    );

    let mut sandbox = Sandbox::default();
    sandbox.settings.sandbox.mode = Mode::Off;
    sandbox.state_dir = Some(state.root.clone());
    sandbox.trusted_checkout =
        crate::sandbox::trusted_checkout(&state.root, "trusted", &project.root);
    sandbox.verification_inputs = Some(inputs.root.clone());
    assert!(
        sandbox.trusted_checkout.is_some(),
        "the fixture must pin the project"
    );
    assert!(
        sandbox.trusted_worktree(&worktree),
        "fixture must be trusted"
    );
    Fixture {
        _state: state,
        _project: project,
        inputs,
        worktree,
        sandbox,
    }
}

#[test]
fn confined_worker_gets_private_dependencies_without_host_execution() {
    let mut fixture = fixture();
    fixture.sandbox.settings.sandbox.mode = Mode::Required;
    fixture.inputs.write("target/debug/deps/fixture", "cached");
    let root = &fixture.worktree;
    assert!(!fixture.sandbox.trusted_worktree(root));
    fixture.sandbox.seed_target(root, "target").unwrap();
    fixture.seed().unwrap();
    let private = root.join("target/debug/deps/fixture");
    assert_eq!(std::fs::read_to_string(&private).unwrap(), "cached");
    std::fs::write(&private, "worker").unwrap();
    fixture.sandbox.seed_target(root, "target").unwrap();
    assert_eq!(std::fs::read_to_string(&private).unwrap(), "worker");
    assert_eq!(fixture.inputs.read("target/debug/deps/fixture"), "cached");
    assert!(root.join("web/node_modules/pkg/index.js").is_file());
    assert!(!fixture.sandbox.trusted_worktree(root));
    fixture.sandbox.seed_target(root, ".verify-target").unwrap();
    assert!(!root.join(".verify-target").exists());
}

#[test]
fn seeds_a_private_copy_that_later_commands_reuse() {
    let fixture = fixture();
    fixture.seed().expect("seed");

    let copied = fixture.worktree.join("web/node_modules/pkg/index.js");
    let copied_meta = std::fs::symlink_metadata(&copied).unwrap();
    // A real private copy: a separate inode, never a hardlink to the seed.
    assert_eq!(copied_meta.nlink(), 1);
    assert_ne!(
        copied_meta.ino(),
        std::fs::symlink_metadata(fixture.inputs.path("web/node_modules/pkg/index.js"))
            .unwrap()
            .ino()
    );
    assert_eq!(std::fs::read(&copied).unwrap(), DEPENDENCY.as_bytes());

    // The .bin link is recreated as a link and never followed.
    let tool = fixture.worktree.join("web/node_modules/.bin/tool");
    let link = std::fs::symlink_metadata(&tool).unwrap();
    assert!(link.file_type().is_symlink());
    assert_eq!(
        std::fs::read_link(&tool).unwrap(),
        Path::new("../pkg/index.js")
    );

    // The seed is untouched and no staging tree is left behind.
    assert_eq!(
        std::fs::read(fixture.inputs.path("web/node_modules/pkg/index.js")).unwrap(),
        DEPENDENCY.as_bytes()
    );
    let leftovers: Vec<String> = std::fs::read_dir(fixture.worktree.join("web"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains(".seed-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // A later command reuses the private copy: untouched, no error.
    let before = std::fs::symlink_metadata(&copied).unwrap();
    fixture.seed().expect("reuse");
    let after = std::fs::symlink_metadata(&copied).unwrap();
    assert_eq!(before.ino(), after.ino());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
}

#[test]
fn never_seeds_an_untrusted_context() {
    let fixture = fixture();

    // A plain directory is not a trusted linked worktree.
    let plain = scratch_root().join(format!("web-seed-plain-{}", Uuid::new_v4()));
    std::fs::create_dir_all(plain.join("web")).unwrap();
    std::fs::write(plain.join("web/package.json"), MANIFEST).unwrap();
    std::fs::write(plain.join("web/package-lock.json"), LOCK).unwrap();
    assert!(fixture.sandbox.seed_web_modules(&plain).is_ok());
    assert!(!plain.join("web/node_modules").exists());
    std::fs::remove_dir_all(&plain).unwrap();

    // Without operator inputs there is nothing to seed from.
    let mut no_inputs = fixture.sandbox.clone();
    no_inputs.verification_inputs = None;
    assert!(no_inputs.seed_web_modules(&fixture.worktree).is_ok());
    assert!(!fixture.worktree.join("web/node_modules").exists());
}

#[test]
fn never_seeds_when_a_manifest_does_not_match_the_inputs() {
    let fixture = fixture();
    let manifest = fixture.worktree.join("web/package.json");
    let lock = fixture.worktree.join("web/package-lock.json");

    // Drifted bytes: no seed and no write.
    std::fs::write(&manifest, format!("{MANIFEST}drift\n")).unwrap();
    assert!(fixture.seed().is_ok());
    assert!(!fixture.worktree.join("web/node_modules").exists());

    // A symlinked manifest is not a regular file: no traversal, no seed.
    std::fs::remove_file(&manifest).unwrap();
    symlink(fixture.inputs.path("web/package.json"), &manifest).unwrap();
    assert!(fixture.seed().is_ok());
    assert!(!fixture.worktree.join("web/node_modules").exists());

    // A missing lockfile cannot match: no seed.
    std::fs::remove_file(&manifest).unwrap();
    std::fs::write(&manifest, MANIFEST).unwrap();
    std::fs::remove_file(&lock).unwrap();
    assert!(fixture.seed().is_ok());
    assert!(!fixture.worktree.join("web/node_modules").exists());
}

#[test]
fn never_seeds_through_a_symlinked_web_or_a_broken_seed() {
    let fixture = fixture();
    let web = fixture.worktree.join("web");

    // A symlinked web/ is never written through.
    let outside = scratch_root().join(format!("web-seed-outside-{}", Uuid::new_v4()));
    std::fs::create_dir_all(outside.join("web")).unwrap();
    std::fs::write(outside.join("web/package.json"), MANIFEST).unwrap();
    std::fs::write(outside.join("web/package-lock.json"), LOCK).unwrap();
    std::fs::remove_dir_all(&web).unwrap();
    symlink(&outside, &web).unwrap();
    assert!(fixture.seed().is_ok());
    assert!(!outside.join("node_modules").exists());
    assert!(!web.join("node_modules").exists());
    std::fs::remove_dir_all(&outside).unwrap();

    // Restore a real web/ and remove the seed directory entirely.
    std::fs::remove_file(&web).unwrap();
    std::fs::create_dir_all(&web).unwrap();
    std::fs::write(web.join("package.json"), MANIFEST).unwrap();
    std::fs::write(web.join("package-lock.json"), LOCK).unwrap();
    let seed = fixture.inputs.path("web/node_modules");
    std::fs::remove_dir_all(&seed).unwrap();
    assert!(fixture.seed().is_ok());
    assert!(!web.join("node_modules").exists());

    // A symlinked seed directory is refused rather than followed.
    let real = scratch_root().join(format!("web-seed-real-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&real).unwrap();
    symlink(&real, &seed).unwrap();
    let error = fixture.seed().unwrap_err();
    assert!(error.contains("not a directory"), "{error}");
    assert!(!web.join("node_modules").exists());
    std::fs::remove_dir_all(&real).unwrap();
}
