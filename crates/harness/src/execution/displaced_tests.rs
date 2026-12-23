//! After a command the tree holds the earlier content of every denied path, or
//! the original is kept and the error names it.

use super::{ManagedProcess, ProcessOutcome};
use crate::fixture::DisposableRepo;
use crate::sandbox::{Mode, Sandbox};
use crate::workspace::Workspace;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

const GIB: u64 = 1024 * 1024 * 1024;

struct Fixture {
    project: DisposableRepo,
    _keep: DisposableRepo,
    state: PathBuf,
}

fn fixture(label: &str) -> Fixture {
    let keep = DisposableRepo::new(&format!("{label}-state"));
    let state = keep.root.canonicalize().unwrap();
    Fixture {
        project: DisposableRepo::new(label),
        _keep: keep,
        state,
    }
}

impl Fixture {
    fn try_run(
        &self,
        script: &str,
        cancellation: Option<&crate::subagents::Cancellation>,
    ) -> Result<ProcessOutcome, String> {
        let mut sandbox = Sandbox::default();
        sandbox.settings.sandbox.mode = Mode::Off;
        sandbox.state_dir = Some(self.state.clone());
        let ws = Workspace::new(self.project.root.clone());
        ManagedProcess::new(&ws, "card", "owner")
            .with_sandbox(sandbox)
            .with_cancellation(cancellation)
            .run("sh", &["-c", script])
            .map_err(|error| error.to_string())
    }

    fn run(&self, script: &str) -> ProcessOutcome {
        let outcome = self.try_run(script, None).expect("run");
        assert_eq!(outcome.exit_status, 0, "{}", outcome.stderr);
        outcome
    }

    fn links(&self, path: &str) -> u64 {
        std::fs::symlink_metadata(self.project.path(path))
            .unwrap()
            .nlink()
    }

    /// An earlier quarantine run with one sparse file.
    fn old_run(&self, name: &str, size: u64, age_hours: u64) -> PathBuf {
        let project = super::snapshot::project_tag(&self.project.root);
        let run = self
            .state
            .join("command-quarantine")
            .join(format!("{project}-{name}"));
        std::fs::create_dir_all(&run).unwrap();
        std::fs::File::create(run.join("data"))
            .unwrap()
            .set_len(size)
            .unwrap();
        let age = std::time::Duration::from_secs(age_hours * 60 * 60);
        std::fs::File::open(&run)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - age)
            .unwrap();
        run
    }
}

/// Whether some file below `dir` whose name starts with `prefix`, or is below
/// such an entry, has this content.
fn holds(dir: &Path, prefix: &str, content: &str) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        let named = entry.file_name().to_string_lossy().starts_with(prefix);
        if path.is_dir() {
            holds(&path, if named { "" } else { prefix }, content)
        } else {
            named && std::fs::read_to_string(path).is_ok_and(|text| text == content)
        }
    })
}

#[test]
fn a_new_hard_link_does_not_stay_on_the_original() {
    let f = fixture("displaced-alias");
    f.run("ln app.rs alias.txt");
    assert!(!f.project.path("alias.txt").exists());
    assert_eq!(f.links("app.rs"), 1);

    // A name outside the watched tree.
    f.run("mkdir -p target; ln parser.rs target/x");
    assert_eq!(f.links("parser.rs"), 1);
}

#[test]
fn a_hard_linked_file_is_still_restored() {
    let f = fixture("displaced-linked");
    let original = f.project.read("config.rs");
    f.run("mkdir -p target; ln config.rs target/x; echo junk > config.rs");
    assert_eq!(f.project.read("config.rs"), original);
    assert_eq!(f.links("config.rs"), 1);
}

#[test]
fn many_names_of_one_new_file_use_one_copy() {
    let f = fixture("displaced-names");
    f.run("echo junk > n0; for i in 1 2 3 4 5; do ln n0 n$i; done");
    let run = std::fs::read_dir(f.state.join("command-quarantine"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut inodes = std::collections::HashSet::new();
    for i in 0..6 {
        let name = format!("n{i}");
        assert!(!f.project.path(&name).exists());
        let copy = run.join(&name);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "junk\n");
        inodes.insert(std::fs::metadata(&copy).unwrap().ino());
    }
    // The last name can move without a copy.
    assert!(inodes.len() <= 2, "{inodes:?}");
}

#[test]
fn a_parent_replaced_by_a_link_is_moved_and_the_files_restored() {
    let f = fixture("displaced-parent");
    f.project.write("src/a", "library");
    f.run("mv src s2 && ln -s s2 src && echo junk > s2/a");
    assert!(std::fs::symlink_metadata(f.project.path("src"))
        .unwrap()
        .is_dir());
    assert_eq!(f.project.read("src/a"), "library");
    assert!(!f.project.path("s2/a").exists());
}

#[test]
fn a_file_replaced_by_a_full_directory_is_restored() {
    let f = fixture("displaced-directory");
    let original = f.project.read("app.rs");
    f.run("rm app.rs && mkdir -p app.rs/sub && touch app.rs/y");
    assert_eq!(f.project.read("app.rs"), original);
}

#[test]
fn an_original_is_kept_when_the_quarantine_cannot_be_used() {
    let f = fixture("displaced-kept");
    let original = f.project.read("config.rs");
    std::fs::write(f.state.join("command-quarantine"), "not a directory").unwrap();
    let error = f
        .try_run("echo junk > config.rs", None)
        .expect_err("must fail");
    assert!(error.contains("command-recovery"), "{error}");
    assert!(holds(&f.state, "command-recovery", &original), "{error}");
}

#[test]
fn unreadable_entries_do_not_stop_the_rewind() {
    let f = fixture("displaced-unreadable");
    f.project.write("src/a", "library");
    f.project.write("secret", "mode");
    let original = f.project.read("app.rs");

    f.run(
        "echo junk >> app.rs; mkdir z; echo s > z/f; chmod 000 z; echo m > m; chmod 000 m; \
         echo junk > src/a; chmod 000 src; chmod 000 secret",
    );

    assert_eq!(f.project.read("app.rs"), original);
    assert_eq!(f.project.read("src/a"), "library");
    assert_eq!(f.project.read("secret"), "mode");
    assert!(!f.project.path("m").exists());
    assert!(!f.project.path("z/f").exists());
    let mode = std::fs::metadata(f.project.path("src"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o700, 0o700);
    f.run("true");
}

#[test]
fn a_name_that_is_not_unicode_is_removed_and_restored() {
    let f = fixture("displaced-bytes");
    let kept = f
        .project
        .root
        .join(std::ffi::OsStr::from_bytes(b"kept\xff"));
    std::fs::write(&kept, "kept").unwrap();

    f.run("echo junk > \"$(printf 'kept\\377')\"; echo new > \"$(printf 'new\\377')\"");

    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "kept");
    assert!(!f
        .project
        .root
        .join(std::ffi::OsStr::from_bytes(b"new\xff"))
        .exists());
}

#[test]
fn a_full_quarantine_never_stops_a_rewind() {
    let f = fixture("displaced-large");
    let app = f.project.read("app.rs");
    let config = f.project.read("config.rs");
    // A .db file is not hashed, so the sparse size costs no time. It alone is
    // above the limit of the quarantine.
    f.run(
        "rm app.rs; mkdir app.rs; truncate -s 11G app.rs/x.db; \
         echo junk > config.rs; echo new > notes.md",
    );
    assert_eq!(f.project.read("app.rs"), app);
    assert_eq!(f.project.read("config.rs"), config);
    assert!(!f.project.path("notes.md").exists());
}

#[test]
fn a_command_does_not_start_above_the_limit_with_recent_content() {
    let f = fixture("displaced-full");
    let original = f.project.read("app.rs");
    let recent = f.old_run("recent", 11 * GIB, 1);
    let error = f
        .try_run("echo junk > app.rs; echo ran > ran", None)
        .expect_err("over the limit");
    assert!(error.contains("command-quarantine"), "{error}");
    assert!(error.contains("less than a day old"), "{error}");
    assert!(recent.exists());
    assert_eq!(f.project.read("app.rs"), original);
    assert!(!f.project.path("ran").exists());
}

#[test]
fn the_oldest_runs_make_room_before_a_command_starts() {
    let f = fixture("displaced-total");
    let older = f.old_run("older", 6 * GIB, 72);
    let old = f.old_run("old", 6 * GIB, 48);
    f.run("true");
    assert!(!older.exists());
    assert!(old.exists());
}

#[test]
fn an_interrupted_command_names_the_quarantine_in_its_error() {
    let f = fixture("displaced-stopped");
    // The run's duration limit interrupts the command after it has written.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let token = crate::subagents::Cancellation::detached()
        .with_deadline(Some(crate::subagents::Deadline::card_budget(deadline)));
    let error = f
        .try_run("echo new > notes.md; sleep 60", Some(&token))
        .expect_err("stopped");
    assert!(error.contains("command-quarantine"), "{error}");
    assert!(error.contains("notes.md"), "{error}");
}
