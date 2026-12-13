//! Windows-only checks for the W6 handle-safe checkpoint path: the capture,
//! undo and redo cycle works with Git on Windows, and restore fails closed on
//! reparse points (junctions, symlink leaves), path swaps and hard links,
//! replacing directory entries instead of writing through a link.
//! These run on the ci.yml windows-latest job; they only compile here
//! (`cargo check --tests --target x86_64-pc-windows-gnu`).
#![cfg(windows)]

use harness::checkpoints::Checkpoints;
use harness::checkpoints_seam::{seam_capture_tool, seam_restore, seam_undo_then_redo};
use std::path::{Path, PathBuf};

/// A fresh state directory and workspace for one test. The names stay short:
/// a snapshot repo stores SHA-256 object names (64 hex digits), and the
/// extended-length path prefix that Git refuses would otherwise push deep
/// sandbox paths past the Windows MAX_PATH limit.
fn sandbox(label: &str) -> (PathBuf, PathBuf) {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let base = std::env::temp_dir().join(format!("w6-{label}-{}", &id[..8]));
    let state = base.join("state");
    let root = base.join("workspace");
    std::fs::create_dir_all(&state).expect("create the state directory");
    std::fs::create_dir_all(&root).expect("create the workspace");
    (state, root)
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

/// A hard link: no privilege needed, and the link shares the target's bytes,
/// which is exactly what the restore must not write through.
fn hard_link(link: &Path, target: &Path) -> bool {
    use windows_sys::Win32::{Foundation::TRUE, Storage::FileSystem::CreateHardLinkW};
    let link = wide(link);
    let target = wide(target);
    unsafe { CreateHardLinkW(link.as_ptr(), target.as_ptr(), std::ptr::null()) == TRUE }
}

/// A symbolic link (file or directory): the reparse point the restore must
/// refuse. Creating one needs developer mode or admin on Windows; where it
/// is unavailable the caller reports the check as not run.
fn symbolic_link(link: &Path, target: &Path) -> bool {
    use windows_sys::Win32::Storage::FileSystem::CreateSymbolicLinkW;
    let link = wide(link);
    let target = wide(target);
    unsafe { CreateSymbolicLinkW(link.as_ptr(), target.as_ptr(), 0) }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

fn exists(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

#[test]
fn capture_undo_redo_cycle_restores_and_reapplies() {
    let (state, root) = sandbox("cycle");
    let store = Checkpoints::open(&state).expect("open checkpoints");
    let file = root.join("notes.txt");
    let id = seam_capture_tool(&store, &root, "write", || {
        std::fs::write(&file, "edited\n").expect("write notes.txt");
    })
    .expect("capture the edit");
    assert_eq!(read(&file), "edited\n");
    let (undo, redo) = seam_undo_then_redo(&store, &id).expect("undo then redo");
    assert_eq!(undo.restored, vec!["notes.txt".to_string()]);
    assert!(undo.conflicts.is_empty(), "{:?}", undo.conflicts);
    assert_eq!(redo.restored, vec!["notes.txt".to_string()]);
    assert_eq!(read(&file), "edited\n", "redo must reapply the edit");
    std::fs::remove_dir_all(&state).ok();
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn undo_removes_a_file_the_tool_created() {
    let (state, root) = sandbox("delete");
    let store = Checkpoints::open(&state).expect("open checkpoints");
    let file = root.join("notes.txt");
    let id = seam_capture_tool(&store, &root, "write", || {
        std::fs::write(&file, "created\n").expect("write notes.txt");
    })
    .expect("capture the edit");
    assert_eq!(read(&file), "created\n");
    let undo = seam_restore(&store, &id, false).expect("undo");
    assert_eq!(undo.restored, vec!["notes.txt".to_string()]);
    assert!(undo.conflicts.is_empty(), "{:?}", undo.conflicts);
    assert!(!exists(&file), "undo must remove the file the tool created");
    std::fs::remove_dir_all(&state).ok();
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn external_edit_is_kept_unless_forced() {
    let (state, root) = sandbox("conflict");
    let store = Checkpoints::open(&state).expect("open checkpoints");
    let file = root.join("notes.txt");
    std::fs::write(&file, "original\n").expect("seed notes.txt");
    let id = seam_capture_tool(&store, &root, "write", || {
        std::fs::write(&file, "edited\n").expect("write notes.txt");
    })
    .expect("capture the edit");
    std::fs::write(&file, "human\n").expect("external edit");
    let kept = seam_restore(&store, &id, false).expect("restore without force");
    assert_eq!(kept.restored, Vec::<String>::new());
    assert_eq!(kept.kept, vec!["notes.txt".to_string()]);
    assert_eq!(kept.conflicts, vec!["notes.txt".to_string()]);
    assert_eq!(read(&file), "human\n", "an external edit must survive");
    let forced = seam_restore(&store, &id, true).expect("restore with force");
    assert_eq!(forced.restored, vec!["notes.txt".to_string()]);
    assert_eq!(read(&file), "original\n");
    std::fs::remove_dir_all(&state).ok();
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn restore_refuses_a_reparse_directory_swapped_into_the_path() {
    let (state, root) = sandbox("junction");
    let store = Checkpoints::open(&state).expect("open checkpoints");
    let dir = root.join("a");
    std::fs::create_dir(&dir).expect("create a");
    let file = dir.join("notes.txt");
    let id = seam_capture_tool(&store, &root, "write", || {
        std::fs::write(&file, "edited\n").expect("write notes.txt");
    })
    .expect("capture the edit");
    // Swap the directory for a reparse point to somewhere else afterwards.
    let outside = root.join("outside");
    std::fs::create_dir(&outside).expect("create outside");
    std::fs::write(outside.join("notes.txt"), "elsewhere\n").expect("seed outside");
    std::fs::remove_file(&file).expect("remove the original");
    std::fs::remove_dir(&dir).expect("remove the original directory");
    if !symbolic_link(&dir, &outside) {
        eprintln!("reparse directory not_run: links need developer mode or admin");
        std::fs::remove_dir_all(&state).ok();
        std::fs::remove_dir_all(&root).ok();
        return;
    }
    let report = seam_restore(&store, &id, false).expect("restore must not hard-fail");
    assert_eq!(report.restored, Vec::<String>::new());
    assert_eq!(report.kept, vec!["a/notes.txt".to_string()]);
    assert_eq!(report.conflicts, vec!["a/notes.txt".to_string()]);
    assert_eq!(
        read(&outside.join("notes.txt")),
        "elsewhere\n",
        "a reparse point must not redirect the restore"
    );
    std::fs::remove_dir_all(&state).ok();
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn restore_refuses_a_symlink_leaf() {
    let (state, root) = sandbox("symlink");
    let store = Checkpoints::open(&state).expect("open checkpoints");
    let file = root.join("notes.txt");
    let id = seam_capture_tool(&store, &root, "write", || {
        std::fs::write(&file, "edited\n").expect("write notes.txt");
    })
    .expect("capture the edit");
    let target = root.join("target.txt");
    std::fs::write(&target, "elsewhere\n").expect("seed target");
    std::fs::remove_file(&file).expect("remove the original");
    if !symbolic_link(&file, &target) {
        eprintln!("symlink leaf not_run: links need developer mode or admin");
        std::fs::remove_dir_all(&state).ok();
        std::fs::remove_dir_all(&root).ok();
        return;
    }
    let report = seam_restore(&store, &id, false).expect("restore must not hard-fail");
    assert_eq!(report.restored, Vec::<String>::new());
    assert_eq!(report.kept, vec!["notes.txt".to_string()]);
    assert_eq!(report.conflicts, vec!["notes.txt".to_string()]);
    assert_eq!(
        read(&target),
        "elsewhere\n",
        "a symlink must not absorb the restore"
    );
    std::fs::remove_dir_all(&state).ok();
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn restore_replaces_a_hard_linked_entry_without_touching_the_other_link() {
    let (state, root) = sandbox("hardlink");
    let store = Checkpoints::open(&state).expect("open checkpoints");
    let file = root.join("notes.txt");
    std::fs::write(&file, "original\n").expect("seed notes.txt");
    let id = seam_capture_tool(&store, &root, "write", || {
        std::fs::write(&file, "edited\n").expect("write notes.txt");
    })
    .expect("capture the edit");
    let other = root.join("other.txt");
    assert!(hard_link(&other, &file), "CreateHardLinkW must work");
    assert_eq!(
        read(&other),
        "edited\n",
        "the hard link shares the edited file"
    );
    let undo = seam_restore(&store, &id, false).expect("undo");
    assert_eq!(undo.restored, vec!["notes.txt".to_string()]);
    assert_eq!(
        read(&file),
        "original\n",
        "undo must restore the workspace entry"
    );
    assert_eq!(
        read(&other),
        "edited\n",
        "a hard link must keep the bytes it pointed at"
    );
    std::fs::remove_dir_all(&state).ok();
    std::fs::remove_dir_all(&root).ok();
}
