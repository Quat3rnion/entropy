//! Unchanged originals are shared between snapshots. A changed file is read
//! again.

use super::{changes, take, Budget, Cache, Originals, Snapshot, CACHED_ROOTS};
use crate::fixture::DisposableRepo;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// A project whose files are old enough to be reused, and a state directory.
fn settled(label: &str) -> (DisposableRepo, DisposableRepo) {
    let project = DisposableRepo::new(label);
    project.write("kept.txt", "kept");
    project.write("edited.txt", "before");
    std::thread::sleep(Duration::from_millis(2100));
    (project, DisposableRepo::new(&format!("{label}-state")))
}

fn copied(
    project: &DisposableRepo,
    state: &DisposableRepo,
    previous: Option<&Snapshot>,
) -> Snapshot {
    let store = Originals::new(Some(&state.root)).unwrap();
    take(&project.root, Some((store, Budget::default())), previous).unwrap()
}

fn inode(snapshot: &Snapshot, path: &str) -> u64 {
    let (copy, _) = snapshot.get(path).unwrap().original.as_ref().unwrap();
    std::fs::metadata(copy).unwrap().ino()
}

#[test]
fn an_unchanged_file_is_linked_not_copied_again() {
    let (project, state) = settled("reuse-link");
    let first = copied(&project, &state, None);
    project.write("edited.txt", "after!");
    let second = copied(&project, &state, Some(&first));

    assert_eq!(inode(&first, "kept.txt"), inode(&second, "kept.txt"));
    assert_ne!(inode(&first, "edited.txt"), inode(&second, "edited.txt"));
    assert_eq!(changes(&first, &second), [PathBuf::from("edited.txt")]);
    drop(first);
    let (copy, _) = second.get("kept.txt").unwrap().original.as_ref().unwrap();
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "kept");
}

#[test]
fn a_same_size_edit_with_a_restored_time_is_detected() {
    let (project, state) = settled("reuse-ctime");
    let first = copied(&project, &state, None);
    let path = project.path("edited.txt");
    let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    std::io::Write::write_all(&mut &file, b"BEFORE").unwrap();
    file.set_modified(modified).unwrap();
    drop(file);

    let after = take(&project.root, None, Some(&first)).unwrap();
    assert_eq!(changes(&first, &after), [PathBuf::from("edited.txt")]);
}

#[test]
fn a_removed_copy_is_made_again() {
    let (project, state) = settled("reuse-removed");
    let first = copied(&project, &state, None);
    let (cached, _) = first.get("kept.txt").unwrap().original.as_ref().unwrap();
    std::fs::remove_file(cached).unwrap();

    let second = copied(&project, &state, Some(&first));
    let (copy, _) = second.get("kept.txt").unwrap().original.as_ref().unwrap();
    assert_eq!(std::fs::read_to_string(copy).unwrap(), "kept");
}

#[test]
fn the_cache_keeps_the_most_recently_used_roots() {
    let empty = || {
        Arc::new(Snapshot {
            files: Default::default(),
            directories: Default::default(),
            _store: None,
        })
    };
    let root = |index: usize| PathBuf::from(format!("/root-{index}"));
    let mut cache = Cache(Vec::new());
    for index in 0..CACHED_ROOTS {
        cache.put(root(index), empty());
    }
    cache.put(root(0), empty());
    cache.put(root(CACHED_ROOTS), empty());

    assert!(cache.get(&root(0)).is_some());
    assert!(cache.get(&root(1)).is_none());
    assert_eq!(cache.0.len(), CACHED_ROOTS);
}

#[test]
fn a_full_directory_moves_without_a_rename_to_its_slot() {
    let dir = DisposableRepo::new("move-across");
    dir.write("from/sub/file", "content");
    let slot = dir.root.join("slot");

    super::move_across(&dir.root.join("from"), &slot).unwrap();

    assert!(!dir.root.join("from").exists());
    assert_eq!(dir.read("slot/sub/file"), "content");
}

#[test]
fn a_file_system_without_a_kernel_change_time_is_read_again() {
    let (project, state) = settled("reuse-content");
    let first = copied(&project, &state, None);
    super::OTHER_FILE_SYSTEM.set(true);
    let second = copied(&project, &state, Some(&first));
    super::OTHER_FILE_SYSTEM.set(false);

    assert_ne!(inode(&first, "kept.txt"), inode(&second, "kept.txt"));
}

#[cfg(target_os = "linux")]
#[test]
fn only_known_local_file_systems_keep_the_change_time() {
    let dir = DisposableRepo::new("change-time");
    assert!(super::keeps_change_time(&dir.root));
    assert!(!super::keeps_change_time(std::path::Path::new(
        "/proc/version"
    )));
}
