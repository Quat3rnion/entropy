//! Windows-only checks for the W6 handle-safe path primitives (milestone W6
//! of the Windows port): a leaf write is confined to the directory the caller
//! pinned. When the tracked parent path is swapped for a reparse point before
//! the write, the write must fail closed instead of escaping into the
//! swapped-in directory. These run on the ci.yml windows-latest job; they
//! only compile here (`cargo check --tests --target x86_64-pc-windows-gnu`).
#![cfg(windows)]

use harness::windows_paths_seam::{write_leaf, Content, Dir};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::CreateSymbolicLinkW;

/// A short temp root: the snapshot repo stores SHA-256 object names, and
/// extended-length paths that Git refuses would push deep paths past the
/// Windows MAX_PATH limit.
fn temp(name: &str) -> PathBuf {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let root = std::env::temp_dir().join(format!("w6-{name}-{}", &id[..8]));
    std::fs::create_dir_all(&root).expect("create the temp root");
    root
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn symbolic_link(link: &Path, target: &Path) -> bool {
    unsafe { CreateSymbolicLinkW(wide(link).as_ptr(), wide(target).as_ptr(), 1) }
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

#[test]
fn unsafe_link_restore_preserves_existing_file() {
    let root = temp("link");
    let file = root.join("a.txt");
    std::fs::write(&file, "original").unwrap();
    let dir = Dir::open_root(&root).unwrap();
    let err = write_leaf(
        &dir,
        "a.txt".as_ref(),
        Some(Content::Symlink(Path::new("other"))),
    )
    .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(read(&file), "original");
    drop(dir);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn an_intact_parent_path_takes_the_write() {
    let root = temp("control");
    let file = root.join("a.txt");
    std::fs::write(&file, "original\n").expect("seed a");
    let dir = Dir::open_root(&root).expect("open root");
    write_leaf(
        &dir,
        std::ffi::OsStr::new("a.txt"),
        Some(Content::File(b"restored\n")),
    )
    .expect("the write must succeed on an intact path");
    assert_eq!(read(&file), "restored\n");
    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn a_swapped_parent_path_confines_the_replacement_to_the_pinned_directory() {
    let root = temp("swap");
    let real = root.join("real");
    std::fs::create_dir(&real).expect("create real");
    std::fs::write(real.join("a.txt"), "original\n").expect("seed a");
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("create elsewhere");
    std::fs::write(elsewhere.join("a.txt"), "elsewhere\n").expect("seed elsewhere");
    // Validate and pin the directory by handle, then swap its path for a
    // reparse point to a different directory at the last boundary: after
    // validation, before the replacement.
    let dir = Dir::open_root(&real).expect("open root");
    let gone = root.join("gone");
    std::fs::rename(&real, &gone).expect("move the pinned directory aside");
    if !symbolic_link(&real, &elsewhere) {
        eprintln!("swap not_run: links need developer mode or admin");
        std::fs::remove_dir_all(&root).ok();
        return;
    }
    write_leaf(
        &dir,
        std::ffi::OsStr::new("a.txt"),
        Some(Content::File(b"restored\n")),
    )
    .expect("the rename resolves inside the pinned handle, the path is irrelevant");
    assert_eq!(
        read(&gone.join("a.txt")),
        "restored\n",
        "the replacement must land in the pinned directory"
    );
    assert_eq!(
        read(&elsewhere.join("a.txt")),
        "elsewhere\n",
        "the write must not escape into the swapped-in directory"
    );
    std::fs::remove_dir_all(&root).ok();
}
