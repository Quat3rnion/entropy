//! Dedicated project folders, protected collection roots and the read-only
//! permission preflight behind POST /api/projects and GET /api/fs/project-roots.

use harness::controller::Controller;
use harness::server::Api;
use harness::types::scratch_root;
use serde_json::{json, Value};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use uuid::Uuid;

/// Tests in this file manipulate process-global state (HOME, for the Git
/// failure injection), so they run one at a time.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: OnceLock<Mutex<()>> = OnceLock::new();
    SERIAL
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn git(folder: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(folder)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn make_checkout(name: &str) -> PathBuf {
    let root = scratch_root().join(format!("{name}-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    git(&root, &["init", "--quiet"]);
    root
}

fn enrollment_query(folder: &Path) -> String {
    format!(
        "/api/fs/enrollment?{}",
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("path", folder.to_str().unwrap())
            .finish()
    )
}

/// A controller whose allowed picker roots are exactly `roots`.
fn fixture(roots: Vec<PathBuf>) -> (Arc<Controller>, Api) {
    let state = Controller::scratch(&format!("project-roots-{}", Uuid::new_v4()));
    let mut controller = Controller::open_fixture(&state, 1).unwrap();
    controller.explorer = harness::fs::FileExplorer::new(roots);
    let controller = Arc::new(controller);
    let api = Api::new(controller.clone());
    (controller, api)
}

fn root_row(rows: &[Value], path: &Path) -> Value {
    rows.iter()
        .find(|row| row["path"].as_str() == Some(path.to_str().unwrap()))
        .unwrap_or_else(|| panic!("root {} missing from the listing", path.display()))
        .clone()
}

#[cfg(unix)]
fn unprivileged() -> bool {
    let euid = unsafe { libc::geteuid() };
    euid != 0
}

#[test]
fn project_roots_endpoint_classifies_each_picker_root_read_only() {
    let _serial = serial();
    let base = scratch_root().join(format!("pr-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&base).unwrap();
    let writable = base.join("writable");
    let locked = base.join("locked");
    let missing = base.join("missing");
    std::fs::create_dir_all(&writable).unwrap();
    std::fs::create_dir_all(&locked).unwrap();
    std::fs::create_dir_all(&missing).unwrap();
    std::fs::write(writable.join("keep.txt"), "content").unwrap();
    let checkout = make_checkout("pr-checkout-root");
    let nested = checkout.join("subfolder");
    std::fs::create_dir_all(&nested).unwrap();
    #[cfg(unix)]
    if unprivileged() {
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    let (_controller, api) = fixture(vec![
        writable.clone(),
        locked.clone(),
        checkout.clone(),
        nested.clone(),
        missing.clone(),
    ]);
    // The root must disappear after the controller opened, so the listing has
    // to report it honestly instead of dropping it.
    std::fs::remove_dir_all(&missing).unwrap();
    let before: Vec<_> = std::fs::read_dir(&writable)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();

    let (status, body) = api.handle("GET", "/api/fs/project-roots", "");
    assert_eq!(status, 200, "{body}");
    let rows: Vec<Value> = serde_json::from_str(&body).unwrap();
    assert_eq!(rows.len(), 5, "{body}");

    let writable_row = root_row(&rows, &writable);
    assert_eq!(
        writable_row,
        json!({"path": writable.to_str().unwrap(), "can_create": true, "can_import": false, "problem": ""})
    );
    let checkout_row = root_row(&rows, &checkout);
    assert_eq!(checkout_row["can_import"], true);
    assert_eq!(checkout_row["can_create"], false);
    assert!(
        checkout_row["problem"].as_str().unwrap().len() > 1,
        "{checkout_row}"
    );
    let nested_row = root_row(&rows, &nested);
    assert_eq!(nested_row["can_import"], false);
    assert_eq!(nested_row["can_create"], false);
    assert!(
        nested_row["problem"].as_str().unwrap().len() > 1,
        "{nested_row}"
    );
    let missing_row = root_row(&rows, &missing);
    assert_eq!(missing_row["can_create"], false);
    assert_eq!(missing_row["can_import"], false);
    assert!(
        missing_row["problem"].as_str().unwrap().contains("missing"),
        "{missing_row}"
    );
    let locked_row = root_row(&rows, &locked);
    assert_eq!(locked_row["can_import"], false);
    let problem = locked_row["problem"].as_str().unwrap();
    #[cfg(unix)]
    if unprivileged() {
        assert_eq!(locked_row["can_create"], false);
        // Concrete, actionable guidance: the controller account and the bind
        // mount fix, and no chmod by the controller.
        assert!(problem.contains("Permission denied"), "{problem}");
        assert!(problem.contains("uid"), "{problem}");
        assert!(problem.contains("gid"), "{problem}");
        assert!(problem.contains("bind-mount"), "{problem}");
        use std::os::unix::fs::MetadataExt;
        let mode = std::fs::symlink_metadata(&locked).unwrap().mode();
        assert_eq!(mode & 0o777, 0o555, "the controller must not chmod");
    } else {
        // The root account can write anywhere; the root stays creatable.
        assert_eq!(locked_row["can_create"], true);
        assert_eq!(problem, "", "{problem}");
    }
    // Other controllers have no read-only access check; the exclusive create
    // remains the enforcement point there.
    #[cfg(not(unix))]
    {
        assert_eq!(locked_row["can_create"], true);
        assert_eq!(problem, "", "{problem}");
    }
    // The preflight is read-only: no probe file may appear in a root.
    let after: Vec<_> = std::fs::read_dir(&writable)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(before, after);
}

#[test]
fn project_roots_listing_is_empty_when_no_root_is_allowed() {
    let _serial = serial();
    let (_controller, api) = fixture(vec![]);
    let (status, body) = api.handle("GET", "/api/fs/project-roots", "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), json!([]));
}

#[test]
fn project_roots_endpoint_requires_the_operator_role() {
    let _serial = serial();
    let root = scratch_root().join(format!("pr-role-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let state = Controller::scratch(&format!("project-roles-{}", Uuid::new_v4()));
    let mut controller = Controller::open_fixture(&state, 1).unwrap();
    controller.explorer = harness::fs::FileExplorer::new(vec![root]);
    controller
        .auth
        .setup_owner("owner", "fixture-pass")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("operator", harness::auth::Role::Operator, "fixture-pass")
        .unwrap();
    let operator = controller
        .auth
        .authenticate("operator", "fixture-pass")
        .unwrap()
        .unwrap();
    controller
        .auth
        .set_password("viewer", harness::auth::Role::Viewer, "fixture-pass")
        .unwrap();
    let viewer = controller
        .auth
        .authenticate("viewer", "fixture-pass")
        .unwrap()
        .unwrap();
    controller.auth.set_required(true).unwrap();
    let api = Api::new(Arc::new(controller));
    assert_eq!(
        api.handle_with_auth("GET", "/api/fs/project-roots", "", Some(&viewer.token))
            .0,
        403
    );
    assert_eq!(
        api.handle_with_auth("GET", "/api/fs/project-roots", "", Some(&operator.token))
            .0,
        200
    );
}

#[test]
fn new_project_creates_one_dedicated_checkout_inside_the_allowed_root() {
    let _serial = serial();
    let base = scratch_root().join(format!("pr-new-{}", Uuid::new_v4()));
    let root = base.join("projects");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("keep.txt"), "collection content").unwrap();
    let (controller, api) = fixture(vec![root.clone()]);
    let before = controller.board.projects().unwrap().len();

    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "  My project  ", "root": root.to_str().unwrap()}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let project: Value = serde_json::from_str(&body).unwrap();
    let child = root.join("My project");
    assert_eq!(project["name"], "My project");
    assert_eq!(project["directory"], child.to_str().unwrap());
    assert!(project["default_branch"].as_str().unwrap().len() > 0);
    assert!(project["git_url"].is_null());
    assert!(child.join(".git/HEAD").is_file());
    // The collection root itself stays plain and its content is untouched.
    assert!(!root.join(".git").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("keep.txt")).unwrap(),
        "collection content"
    );
    // The new folder is a real, empty working tree with no remote.
    git(&child, &["rev-parse", "--is-inside-work-tree"]);
    let files = Command::new("git")
        .current_dir(&child)
        .args(["ls-files"])
        .output()
        .unwrap();
    assert!(files.stdout.is_empty());
    let remotes = Command::new("git")
        .current_dir(&child)
        .args(["remote"])
        .output()
        .unwrap();
    assert!(remotes.stdout.is_empty());
    assert_eq!(controller.board.projects().unwrap().len(), before + 1);

    // A collision is refused without touching the existing project folder.
    std::fs::write(child.join("notes.txt"), "keep me").unwrap();
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "My project", "root": root.to_str().unwrap()}).to_string(),
    );
    assert_eq!(status, 409, "{body}");
    assert_eq!(
        std::fs::read_to_string(child.join("notes.txt")).unwrap(),
        "keep me"
    );
    assert!(child.join(".git").exists());
    assert_eq!(controller.board.projects().unwrap().len(), before + 1);

    // Another name in the same root still works.
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "second", "root": root.to_str().unwrap()}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let project: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(project["directory"], root.join("second").to_str().unwrap());
    assert!(root.join("second").join(".git/HEAD").is_file());
}

#[test]
fn new_project_rejects_unsafe_names_without_side_effects() {
    let _serial = serial();
    let base = scratch_root().join(format!("pr-names-{}", Uuid::new_v4()));
    let root = base.join("projects");
    std::fs::create_dir_all(&root).unwrap();
    let (controller, api) = fixture(vec![root.clone()]);
    let before = controller.board.projects().unwrap().len();
    let long_valid = "x".repeat(255);
    for name in [
        "",
        "   ",
        ".",
        "..",
        ".git",
        ".GIT",
        "a/b",
        "a\\b",
        "a\tb",
        "a\0b",
        "../escape",
        &format!("{}.folder", "x".repeat(256)),
    ] {
        let (status, body) = api.handle(
            "POST",
            "/api/projects",
            &json!({"name": name, "root": root.to_str().unwrap()}).to_string(),
        );
        assert_eq!(status, 400, "name {name:?}: {body}");
    }
    // No entry and no project row may survive a rejected name.
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    assert_eq!(controller.board.projects().unwrap().len(), before);
    // A 255-byte name is accepted.
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": long_valid, "root": root.to_str().unwrap()}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    assert!(root.join(&long_valid).join(".git/HEAD").is_file());
}

#[test]
fn new_project_requires_an_exact_plain_writable_root() {
    let _serial = serial();
    let base = scratch_root().join(format!("pr-root-{}", Uuid::new_v4()));
    let root = base.join("projects");
    let sub = root.join("sub");
    let outside = base.join("outside");
    for dir in [&root, &sub, &outside] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let checkout = make_checkout("pr-root-checkout");
    let (controller, api) = fixture(vec![root.clone(), checkout.clone()]);
    let before = controller.board.projects().unwrap().len();
    for bad in [
        sub.to_str().unwrap(),                   // inside a root but not the root
        outside.to_str().unwrap(),               // not an allowed root
        &format!("{}/", root.to_str().unwrap()), // not the exact root string
        "",
        checkout.to_str().unwrap(), // a Git checkout root: import it
    ] {
        let (status, body) = api.handle(
            "POST",
            "/api/projects",
            &json!({"name": "demo", "root": bad}).to_string(),
        );
        assert_eq!(status, 400, "root {bad:?}: {body}");
    }
    // An explicit null keeps the legacy behavior: a project without a directory.
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "legacy", "root": null}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let project: Value = serde_json::from_str(&body).unwrap();
    assert!(project["directory"].is_null());
    // A non-string root is refused.
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "demo", "root": 5}).to_string(),
    );
    assert_eq!(status, 400, "{body}");
    // Only the legacy row exists; every refused request left no trace.
    let projects = controller.board.projects().unwrap();
    assert_eq!(projects.len(), before + 1);
    assert!(projects.iter().all(|project| project.name == "legacy"));
    // The root gained no project child; only the pre-made subfolder is there.
    let entries: Vec<_> = std::fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, vec![std::ffi::OsString::from("sub")]);
    assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
}

#[test]
#[cfg(unix)]
fn new_project_permission_denial_is_actionable_and_never_chmods() {
    let _serial = serial();
    if !unprivileged() {
        return;
    }
    let base = scratch_root().join(format!("pr-deny-{}", Uuid::new_v4()));
    let parent = base.join("parent");
    let root = parent.join("projects");
    std::fs::create_dir_all(&root).unwrap();
    let (controller, api) = fixture(vec![root.clone()]);
    let before = controller.board.projects().unwrap().len();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "demo", "root": root.to_str().unwrap()}).to_string(),
    );
    assert_eq!(status, 400, "{body}");
    let error = body.to_string();
    assert!(error.contains("Permission denied"), "{body}");
    assert!(error.contains("cannot write"), "{body}");
    assert!(error.contains("uid"), "{body}");
    assert!(error.contains("gid"), "{body}");
    assert!(error.contains("bind-mount"), "{body}");
    use std::os::unix::fs::MetadataExt;
    assert_eq!(
        std::fs::symlink_metadata(&root).unwrap().mode() & 0o777,
        0o555
    );
    assert_eq!(controller.board.projects().unwrap().len(), before);

    // A root that cannot be entered reports the traverse failure instead.
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o600)).unwrap();
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "demo", "root": root.to_str().unwrap()}).to_string(),
    );
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("cannot enter"), "{body}");
    assert!(body.contains("uid"), "{body}");
    assert_eq!(controller.board.projects().unwrap().len(), before);
}

#[test]
fn failed_git_initialization_leaves_no_orphan_folder_or_project() {
    let _serial = serial();
    let base = scratch_root().join(format!("pr-orphan-{}", Uuid::new_v4()));
    let root = base.join("projects");
    std::fs::create_dir_all(&root).unwrap();
    let (controller, api) = fixture(vec![root.clone()]);
    let before = controller.board.projects().unwrap().len();
    // Git refuses to initialize with an invalid init.defaultBranch; the user
    // config is the one lever that survives the controller's Git sanitizing.
    let home = scratch_root().join(format!("pr-orphan-home-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(
        home.join(".gitconfig"),
        "[init]\n\tdefaultBranch = \"feat ure\"\n",
    )
    .unwrap();
    let original = std::env::var_os("HOME");
    std::env::set_var("HOME", &home);
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "orphan", "root": root.to_str().unwrap()}).to_string(),
    );
    match original {
        Some(value) => std::env::set_var("HOME", value),
        None => std::env::remove_var("HOME"),
    }
    assert_eq!(status, 400, "{body}");
    assert!(
        !root.join("orphan").exists(),
        "the failed folder must be removed"
    );
    assert_eq!(controller.board.projects().unwrap().len(), before);
    // The root is still usable afterwards.
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "orphan", "root": root.to_str().unwrap()}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    assert!(root.join("orphan").join(".git/HEAD").is_file());
}

#[test]
fn plain_collection_roots_are_never_initialized_but_subfolders_still_work() {
    let _serial = serial();
    let base = scratch_root().join(format!("pr-collection-{}", Uuid::new_v4()));
    let root = base.join("collection");
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("notes.txt"), "existing content").unwrap();
    let (controller, api) = fixture(vec![root.clone()]);
    let project = controller.board.create_project("collection init").unwrap();
    let route = format!("/api/projects/{}/location", project.id);

    // The enrollment preview refuses the collection root itself.
    let (status, body) = api.handle("GET", &enrollment_query(&root), "");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("collection root"), "{body}");
    // Canonical aliases of the root are refused the same way.
    let alias = root.join("selflink");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    let (status, body) = api.handle("GET", &enrollment_query(&alias), "");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("collection root"), "{body}");
    let dotted = format!("{}/.", root.to_str().unwrap());
    let (status, body) = api.handle("GET", &enrollment_query(Path::new(&dotted)), "");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("collection root"), "{body}");
    // Every location mutation refuses to initialize the collection root.
    for directory in [
        root.to_str().unwrap(),
        alias.to_str().unwrap(),
        dotted.as_str(),
    ] {
        let (status, body) = api.handle(
            "POST",
            &route,
            &json!({"directory": directory, "initialize_git": true}).to_string(),
        );
        assert_eq!(status, 400, "{directory}: {body}");
        assert!(body.contains("collection root"), "{directory}: {body}");
    }
    assert!(!root.join(".git").exists());
    assert!(alias.is_symlink());

    // A plain subfolder keeps the existing preview, confirmation and init.
    let (status, body) = api.handle("GET", &enrollment_query(&sub), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"kind": "plain", "agents_md": "missing"})
    );
    let (status, body) = api.handle(
        "POST",
        &route,
        &json!({"directory": sub, "initialize_git": true}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    assert!(sub.join(".git/HEAD").is_file());
    assert_eq!(
        std::fs::read_to_string(sub.join("notes.txt")).unwrap(),
        "existing content"
    );
}

#[test]
fn checkout_roots_keep_the_existing_import_flow() {
    let _serial = serial();
    let checkout = make_checkout("pr-import-checkout");
    let sub = checkout.join("subfolder");
    std::fs::create_dir_all(&sub).unwrap();
    let (controller, api) = fixture(vec![checkout.clone(), sub.clone()]);
    // The checkout root previews as a checkout and imports unchanged.
    let (status, body) = api.handle("GET", &enrollment_query(&checkout), "");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"kind": "checkout", "agents_md": "missing"})
    );
    let project = controller.board.create_project("import").unwrap();
    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{}/location", project.id),
        &json!({"directory": checkout}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    // A subfolder of the checkout still imports (existing subfolder flow).
    let other = controller.board.create_project("import subfolder").unwrap();
    let (status, body) = api.handle(
        "POST",
        &format!("/api/projects/{}/location", other.id),
        &json!({"directory": sub}).to_string(),
    );
    assert_eq!(status, 200, "{body}");
    let located: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        located["directory"],
        sub.canonicalize().unwrap().to_str().unwrap()
    );
}

#[test]
fn phone_controller_keeps_legacy_creation_and_refuses_roots() {
    let _serial = serial();
    let dir = Controller::scratch(&format!("pr-phone-{}", Uuid::new_v4()));
    let mut controller =
        Controller::open_fixture_for_platform(&dir, 1, harness::platform::Platform::AndroidLocal)
            .unwrap();
    controller.explorer = harness::fs::FileExplorer::new(vec![dir.join("projects")]);
    let api = Api::new(Arc::new(controller));
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "phone"}).to_string(),
    );
    assert_eq!(status, 201, "{body}");
    let project: Value = serde_json::from_str(&body).unwrap();
    assert!(
        project["directory"].is_string(),
        "legacy phone workspace: {body}"
    );
    let (status, body) = api.handle(
        "POST",
        "/api/projects",
        &json!({"name": "phone", "root": "/somewhere"}).to_string(),
    );
    assert_eq!(status, 400, "{body}");
}
