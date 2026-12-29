//! Remote Git operations over the helper protocol, against real
//! disposable local repositories. Runs only under `TMPDIR=/arboretum`
//! (the scratch helper below) and never touches a live host.

use harness::remote_helper::{Client, HelperServer};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::JoinHandle;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("entropy-remote-git-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Entropy Test",
            "-c",
            "user.email=test@example.com",
        ])
        .args(args)
        .output()
        .expect("git is available");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// Give a repository a local identity so server-side git commands that
/// create commits (stash) work without inheriting the host's config.
fn set_identity(dir: &Path) {
    git(dir, &["config", "user.name", "Entropy Test"]);
    git(dir, &["config", "user.email", "test@example.com"]);
}

fn connected() -> (Client<UnixStream, UnixStream>, JoinHandle<()>) {
    let (client_side, mut server_side) = UnixStream::pair().unwrap();
    let handle = std::thread::spawn(move || {
        let mut reader = server_side.try_clone().unwrap();
        let mut server = HelperServer::new();
        server.serve(&mut reader, &mut server_side);
    });
    let mut client = Client::new(client_side.try_clone().unwrap(), client_side);
    client.hello().unwrap();
    (client, handle)
}

fn select(client: &mut Client<UnixStream, UnixStream>, path: impl AsRef<Path>) -> String {
    client
        .select_root(path.as_ref().to_str().unwrap())
        .unwrap()
        .root
}

/// A repository with one commit and a file, ready to be cloned.
fn seeded_repo(tag: &str) -> PathBuf {
    let dir = scratch(tag);
    git(&dir, &["init", "-b", "main", "."]);
    set_identity(&dir);
    std::fs::write(dir.join("app.txt"), "first\n").unwrap();
    git(&dir, &["add", "app.txt"]);
    git(&dir, &["commit", "-m", "first commit"]);
    dir
}

#[test]
fn init_read_and_write_operations_work_on_a_local_repo() {
    let (mut client, server) = connected();
    let parent = scratch("init-parent");
    let parent_root = select(&mut client, &parent);
    let repo = client.git_init(&parent_root, "repo").unwrap();
    let repo_path = PathBuf::from(&repo);
    assert!(repo_path.join(".git").exists());
    set_identity(&repo_path);
    std::fs::write(repo_path.join("app.txt"), "first\n").unwrap();
    git(&repo_path, &["add", "app.txt"]);
    git(&repo_path, &["commit", "-m", "first commit"]);

    let root = select(&mut client, &repo);

    // Reads: status, log, branches and the commit diff.
    let status = client.git_status(&root).unwrap();
    assert!(!status.branch.is_empty());
    assert!(!status.head.is_empty());
    assert_eq!(status.dirty_files, 0);

    let log = client.git_log(&root, None, false, 10, None).unwrap();
    assert_eq!(log.commits.len(), 1);
    assert_eq!(log.commits[0].subject, "first commit");

    let branches = client.git_branches(&root).unwrap();
    assert!(branches
        .iter()
        .any(|b| b.name == status.branch && b.current));

    let diff = client.git_commit_diff(&root, &log.commits[0].sha).unwrap();
    assert!(!diff.truncated);
    assert!(diff.files.iter().any(|file| file["path"] == "app.txt"));

    // File history lists the commits that touched one path.
    let history = client.git_file_history(&root, "app.txt", 10).unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].subject, "first commit");

    // Branch writes: create, switch, delete keeps work safe.
    client.git_create_branch(&root, "feature").unwrap();
    client.git_checkout_branch(&root, "feature").unwrap();
    assert_eq!(client.git_status(&root).unwrap().branch, "feature");
    client.git_checkout_branch(&root, &status.branch).unwrap();
    client.git_delete_branch(&root, "feature").unwrap();

    // Stash writes: push, apply and drop around one dirty file.
    std::fs::write(repo_path.join("app.txt"), "dirty\n").unwrap();
    client.git_stash_push(&root, "work in progress").unwrap();
    assert_eq!(
        std::fs::read_to_string(repo_path.join("app.txt")).unwrap(),
        "first\n"
    );
    let stashes = client.git_stashes(&root).unwrap();
    assert_eq!(stashes.len(), 1);
    client.git_stash_apply(&root, 0).unwrap();
    assert_eq!(
        std::fs::read_to_string(repo_path.join("app.txt")).unwrap(),
        "dirty\n"
    );
    client.git_stash_drop(&root, 0).unwrap();
    assert!(client.git_stashes(&root).unwrap().is_empty());

    drop(client);
    server.join().unwrap();
}

#[test]
fn clone_validates_urls_and_lands_under_the_parent() {
    let (mut client, server) = connected();
    let source = seeded_repo("clone-source");
    let parent = scratch("clone-parent");
    let root = select(&mut client, &parent);

    // Credentials in the URL are refused before anything runs.
    let err = client
        .git_clone(&root, "https://user:pass@host/repo.git", Some("x"), None)
        .unwrap_err();
    assert_eq!(err.code, "invalid_request");

    // file://, http:// and plain paths are refused in production.
    for bad in [
        format!("file://{}", source.to_str().unwrap()),
        "http://git.example.com/repo.git".to_string(),
        source.to_str().unwrap().to_string(),
    ] {
        assert_eq!(
            client
                .git_clone(&root, &bad, Some("x"), None)
                .unwrap_err()
                .code,
            "invalid_request",
            "{bad}"
        );
    }

    // A scoped HTTPS clone lands under the parent. The URL never resolves
    // on the network: a local insteadOf rewrite points it at the fixture
    // repo, so the test stays on a real local Git repository.
    let url = "https://clone.test/repo.git";
    let rewrite = scratch("clone-rewrite");
    std::fs::write(
        rewrite.join("gitconfig"),
        format!(
            "[url \"{}\"]\n\tinsteadOf = {}\n",
            source.to_str().unwrap(),
            url
        ),
    )
    .unwrap();
    // SAFETY-free: the config only rewrites this one prefix, so parallel
    // tests that run git are unaffected.
    std::env::set_var("GIT_CONFIG_GLOBAL", rewrite.join("gitconfig"));
    let path = client.git_clone(&root, url, Some("repo"), None).unwrap();
    assert!(Path::new(&path).join(".git").exists());
    assert_eq!(
        std::fs::read_to_string(Path::new(&path).join("app.txt")).unwrap(),
        "first\n"
    );
    std::env::remove_var("GIT_CONFIG_GLOBAL");

    // An existing non-empty target conflicts; nothing is replayed.
    std::fs::create_dir_all(parent.join("busy")).unwrap();
    std::fs::write(parent.join("busy/file"), "x").unwrap();
    let err = client
        .git_clone(&root, &url, Some("busy"), None)
        .unwrap_err();
    assert_eq!(err.code, "conflict");

    // The clone is a usable checkout.
    let clone_root = select(&mut client, &path);
    let status = client.git_status(&clone_root).unwrap();
    assert_eq!(status.dirty_files, 0);

    drop(client);
    server.join().unwrap();
}

#[test]
fn invalid_inputs_and_unselected_roots_are_refused() {
    let (mut client, server) = connected();
    let parent = scratch("reject-parent");
    let root = select(&mut client, &parent);

    // Folder names must be one plain component.
    for bad in ["a/b", "..", "-x", "with space"] {
        assert_eq!(
            client.git_init(&root, bad).unwrap_err().code,
            "invalid_request",
            "{bad}"
        );
    }
    // A git method on an unselected handle never resolves.
    let err = client.git_status("not-a-handle").unwrap_err();
    assert_eq!(err.code, "not_found");
    // Git on a folder that is not a repository says so.
    let plain = select(&mut client, scratch("plain").to_str().unwrap());
    let err = client.git_status(&plain).unwrap_err();
    assert_eq!(err.code, "not_found");

    drop(client);
    server.join().unwrap();
}
