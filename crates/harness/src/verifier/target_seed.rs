//! Seed a private Cargo target directory into a fresh checkout.
//!
//! The seed is a *dependency-only* `target/` built from a trusted, clean
//! main: `cargo test --locked --no-run` into a fresh empty target directory,
//! then `cargo clean -p` for every workspace member (see `docs/install.md`).
//! That leaves dependency artifacts and drops every workspace-member output
//! and fingerprint, so a copy can never satisfy a candidate's fingerprints:
//! cargo always recompiles the checkout's own crates while reusing the
//! pinned dependency builds. Verification therefore never reuses a workspace
//! binary built from another revision.
//!
//! The copy is a real filesystem copy, never a link farm:
//!
//! * regular files are copied independently, so hardlinked pairs inside the
//!   seed (cargo hardlinks bin artifacts) become separate inodes and the
//!   trusted seed can never be mutated through a copy;
//! * symlinks are recreated, never followed, so a link cannot drag in data
//!   from outside the seed or loop back on itself;
//! * on Linux each file first tries a copy-on-write reflink (`FICLONE`) and
//!   falls back to a streaming copy when the filesystem does not support it
//!   (ext4, or a seed on another device);
//! * build timestamps are preserved so cargo's fingerprint checks see the
//!   same state the trusted build left behind;
//! * the tree is staged beside the destination and renamed into place
//!   atomically, and an existing destination is never touched.

#[cfg(target_os = "linux")]
mod seeding {
    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use std::path::{Component, Path};

    /// Copy the operator-prepared `seed` target directory into `checkout`
    /// under the relative directory name `target` (`"target"` for a worker's
    /// private build, `".verify-target"` for a default verification).
    ///
    /// Fails rather than overwrite: an existing destination, a missing seed,
    /// or any copy error leaves the checkout untouched and removes the
    /// staging tree.
    pub(crate) fn prepare(seed: &Path, checkout: &Path, target: &str) -> Result<(), String> {
        let name = single_component(target)?;
        let seed_meta = std::fs::symlink_metadata(seed)
            .map_err(|error| format!("seed {}: {error}", seed.display()))?;
        if !seed_meta.is_dir() {
            return Err(format!("seed {} is not a directory", seed.display()));
        }
        if !checkout.is_dir() {
            return Err(format!("checkout {} does not exist", checkout.display()));
        }
        let dest = checkout.join(name);
        if dest.symlink_metadata().is_ok() {
            return Err(format!(
                "refusing to overwrite existing {} in {}",
                name,
                checkout.display()
            ));
        }

        // Stage beside the destination so the final rename stays on one
        // filesystem and is atomic. A unique name keeps concurrent seeds apart.
        let staging = checkout.join(format!(".{name}.seed-{}", uuid::Uuid::new_v4()));
        if let Err(error) = stage(seed, &staging).and_then(|()| rename(&staging, &dest)) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(error);
        }
        Ok(())
    }

    /// `target` must be one plain relative path component: no separator, no
    /// `.`, `..`, or absolute path that could escape the checkout.
    fn single_component(target: &str) -> Result<&str, String> {
        let mut components = Path::new(target).components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(name)), None) => name
                .to_str()
                .ok_or_else(|| format!("target {target:?} is not valid UTF-8")),
            _ => Err(format!("target {target:?} must be a single directory name")),
        }
    }

    fn stage(seed: &Path, staging: &Path) -> Result<(), String> {
        std::fs::create_dir(staging)
            .map_err(|error| format!("stage {}: {error}", staging.display()))?;
        copy_tree(seed, staging)
    }

    fn rename(staging: &Path, dest: &Path) -> Result<(), String> {
        std::fs::rename(staging, dest).map_err(|error| format!("place {}: {error}", dest.display()))
    }

    /// Recursively copy `src` into `dst`. Both name an existing directory.
    fn copy_tree(src: &Path, dst: &Path) -> Result<(), String> {
        let mut entries = std::fs::read_dir(src)
            .map_err(|error| format!("read {}: {error}", src.display()))?
            .collect::<io::Result<Vec<_>>>()
            .map_err(|error| format!("read {}: {error}", src.display()))?;
        // Deterministic order keeps failures reproducible and tests stable.
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let from = src.join(entry.file_name());
            let to = dst.join(entry.file_name());
            // lstat: never follow a symlink, and capture timestamps before the
            // copy reads the file and perturbs its access time.
            let meta = std::fs::symlink_metadata(&from)
                .map_err(|error| format!("inspect {}: {error}", from.display()))?;
            let file_type = meta.file_type();
            if file_type.is_dir() {
                std::fs::create_dir(&to)
                    .map_err(|error| format!("create {}: {error}", to.display()))?;
                copy_tree(&from, &to)?;
            } else if file_type.is_symlink() {
                let link_to = std::fs::read_link(&from)
                    .map_err(|error| format!("read link {}: {error}", from.display()))?;
                symlink(&link_to, &to)
                    .map_err(|error| format!("link {}: {error}", to.display()))?;
                // A symlink's own timestamps need AT_SYMLINK_NOFOLLOW; cargo
                // does not fingerprint links in a target directory.
                continue;
            } else if file_type.is_file() {
                copy_file(&from, &to)?;
            } else {
                // FIFOs, sockets and device nodes never occur in a cargo
                // target directory; skipping them stays faithful to what
                // cargo itself produces.
                continue;
            }
            restore_metadata(&from, &to, &meta)?;
        }
        Ok(())
    }

    /// Copy one regular file. On Linux try a copy-on-write reflink first and
    /// fall back to a streaming copy when the filesystem refuses it (ext4, or
    /// a seed on a different device). Never a hard link: the destination is a
    /// new inode.
    fn copy_file(from: &Path, to: &Path) -> Result<(), String> {
        // `mut` so the streaming fallback can read from it; the reflink attempt
        // only needs a shared borrow.
        let mut source =
            File::open(from).map_err(|error| format!("open {}: {error}", from.display()))?;
        let mut dest = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(to)
            .map_err(|error| format!("create {}: {error}", to.display()))?;
        // FICLONE clones data blocks copy-on-write. Any refusal (unsupported
        // filesystem, cross-device) falls through to the streaming copy.
        let reflinked = unsafe { libc::ioctl(dest.as_raw_fd(), libc::FICLONE, source.as_raw_fd()) };
        if reflinked == 0 {
            return Ok(());
        }
        io::copy(&mut source, &mut dest)
            .map_err(|error| format!("copy {}: {error}", to.display()))?;
        Ok(())
    }

    /// Apply the seed's permission bits and build timestamps to a copied path.
    /// Directories are restored after their contents (post-order) so creating
    /// child entries cannot re-dirty a parent mtime already set.
    fn restore_metadata(from: &Path, to: &Path, meta: &std::fs::Metadata) -> Result<(), String> {
        std::fs::set_permissions(to, std::fs::Permissions::from_mode(meta.mode()))
            .map_err(|error| format!("chmod {}: {error}", to.display()))?;
        let accessed = meta
            .accessed()
            .map_err(|error| format!("read access time of {}: {error}", from.display()))?;
        let modified = meta
            .modified()
            .map_err(|error| format!("read build time of {}: {error}", from.display()))?;
        let times = std::fs::FileTimes::new()
            .set_accessed(accessed)
            .set_modified(modified);
        // Reopen without following anything; restoring timestamps needs no
        // write access, so a read-only seed file (mode 0444) still works.
        let file = File::open(to).map_err(|error| format!("open {}: {error}", to.display()))?;
        file.set_times(times)
            .map_err(|error| format!("timestamp {}: {error}", to.display()))?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(crate) use seeding::prepare;

/// Seeding a trusted target is a Linux optimization; elsewhere cargo simply
/// builds from scratch. Never reached: `trusted_worktree` is Linux-only.
#[cfg(not(target_os = "linux"))]
pub(crate) fn prepare(
    _seed: &std::path::Path,
    _checkout: &std::path::Path,
    _target: &str,
) -> Result<(), String> {
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::seeding::prepare;
    use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, UNIX_EPOCH};

    fn temp(label: &str) -> PathBuf {
        let base = crate::types::scratch_root();
        std::fs::create_dir_all(&base).expect("scratch root");
        let path = base.join(format!("target-seed-{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("temp dir");
        path
    }

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).expect("parent");
        std::fs::write(path, content).expect("write");
    }

    fn staging_leftovers(checkout: &Path) -> Vec<String> {
        std::fs::read_dir(checkout)
            .expect("read checkout")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name| name.contains(".seed-"))
            .collect()
    }

    #[test]
    fn copies_a_nested_tree_byte_for_byte() {
        let root = temp("nested");
        let seed = root.join("seed");
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        write(
            &seed.join("debug/.fingerprint/serde-0123456789abcdef/lib-serde"),
            "dep",
        );
        write(
            &seed.join("debug/deps/libserde-0123456789abcdef.rlib"),
            "artifact",
        );
        write(&seed.join("debug/harness"), "bin");

        prepare(&seed, &checkout, ".verify-target").expect("prepare");

        let dest = checkout.join(".verify-target");
        assert!(dest.is_dir());
        assert_eq!(
            std::fs::read(dest.join("debug/.fingerprint/serde-0123456789abcdef/lib-serde"))
                .unwrap(),
            b"dep"
        );
        assert_eq!(
            std::fs::read(dest.join("debug/deps/libserde-0123456789abcdef.rlib")).unwrap(),
            b"artifact"
        );
        assert_eq!(std::fs::read(dest.join("debug/harness")).unwrap(), b"bin");
        // The seed is untouched.
        assert!(seed.join("debug/harness").is_file());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn refuses_to_overwrite_an_existing_destination() {
        let root = temp("exists");
        let seed = root.join("seed");
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        write(&seed.join("debug/harness"), "seed");
        write(&checkout.join("target/harness"), "preexisting");

        let error = prepare(&seed, &checkout, "target").unwrap_err();
        assert!(error.contains("refusing to overwrite"), "{error}");
        // The pre-existing target is left exactly as it was.
        assert_eq!(
            std::fs::read(checkout.join("target/harness")).unwrap(),
            b"preexisting"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rejects_a_seed_that_is_not_a_directory() {
        let root = temp("not-dir");
        let seed = root.join("seed");
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        write(&seed, "i am a file");

        let error = prepare(&seed, &checkout, "target").unwrap_err();
        assert!(error.contains("not a directory"), "{error}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn rejects_a_target_that_is_not_a_single_component() {
        let root = temp("bad-target");
        let seed = root.join("seed");
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        write(&seed.join("x"), "x");

        for target in ["", "a/b", "..", "/abs", "."] {
            let error = prepare(&seed, &checkout, target).unwrap_err();
            assert!(
                error.contains("single directory name") || error.contains("not valid UTF-8"),
                "{target}: {error}"
            );
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn recreates_symlinks_without_following_them() {
        let root = temp("symlink");
        let seed = root.join("seed");
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        write(&seed.join("real"), "contents");
        std::fs::create_dir_all(seed.join("sub")).unwrap();
        // A relative link inside the tree and an absolute link pointing at a
        // file outside the seed with different contents.
        symlink("../real", seed.join("sub/relative")).unwrap();
        symlink("/etc/hostname", seed.join("absolute")).unwrap();

        prepare(&seed, &checkout, "target").expect("prepare");

        let dest = checkout.join("target");
        let rel = std::fs::symlink_metadata(dest.join("sub/relative")).unwrap();
        assert!(rel.file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(dest.join("sub/relative")).unwrap(),
            Path::new("../real")
        );
        // Following it would have copied /etc/hostname; it must stay a link.
        let abs = std::fs::symlink_metadata(dest.join("absolute")).unwrap();
        assert!(abs.file_type().is_symlink());
        assert_eq!(
            std::fs::read_link(dest.join("absolute")).unwrap(),
            Path::new("/etc/hostname")
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn breaks_hardlinks_so_the_seed_is_never_mutated() {
        let root = temp("hardlink");
        let seed = root.join("seed");
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        write(&seed.join("a"), "shared");
        std::fs::hard_link(seed.join("a"), seed.join("b")).unwrap();

        prepare(&seed, &checkout, "target").expect("prepare");

        let dest = checkout.join("target");
        let a = std::fs::symlink_metadata(dest.join("a")).unwrap();
        let b = std::fs::symlink_metadata(dest.join("b")).unwrap();
        assert_eq!(a.nlink(), 1, "destination must not be a hard link");
        assert_eq!(b.nlink(), 1);
        assert_ne!(a.ino(), b.ino());
        assert_eq!(std::fs::read(dest.join("a")).unwrap(), b"shared");
        assert_eq!(std::fs::read(dest.join("b")).unwrap(), b"shared");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn preserves_build_timestamps() {
        let root = temp("times");
        let seed = root.join("seed");
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        write(&seed.join("debug/harness"), "bin");
        // Pin a distinctive build time in the past.
        let past = UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        std::fs::File::open(seed.join("debug/harness"))
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_accessed(past)
                    .set_modified(past),
            )
            .unwrap();

        prepare(&seed, &checkout, "target").expect("prepare");

        // The copy must carry the seed's build times exactly. Assert against
        // the value we set, not the seed's post-copy state: a relatime mount
        // would let prepare's read bump the seed's atime and make a
        // seed-versus-copy comparison environment-dependent.
        let copied = std::fs::symlink_metadata(checkout.join("target/debug/harness")).unwrap();
        assert_eq!(copied.modified().unwrap(), past);
        assert_eq!(copied.accessed().unwrap(), past);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn leaves_no_staging_tree_behind_on_success() {
        let root = temp("no-staging");
        let seed = root.join("seed");
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        write(&seed.join("debug/harness"), "bin");

        prepare(&seed, &checkout, ".verify-target").expect("prepare");

        assert!(staging_leftovers(&checkout).is_empty());
        assert!(checkout.join(".verify-target").is_dir());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn cleans_up_staging_when_the_copy_fails() {
        let root = temp("cleanup");
        let seed = root.join("seed");
        let checkout = root.join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        std::fs::create_dir_all(seed.join("nested")).unwrap();
        write(&seed.join("nested/deep"), "x");
        // An unreadable directory makes read_dir fail mid-copy. Root bypasses
        // the permission bit, so only assert the failure path when not root.
        std::fs::set_permissions(seed.join("nested"), std::fs::Permissions::from_mode(0o000))
            .unwrap();
        let is_root = unsafe { libc::geteuid() == 0 };

        let result = prepare(&seed, &checkout, "target");
        if !is_root {
            assert!(result.is_err(), "unreadable seed dir must fail the copy");
        }
        // Whatever happened, no staging tree may remain.
        assert!(staging_leftovers(&checkout).is_empty());
        std::fs::set_permissions(seed.join("nested"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::remove_dir_all(&root).ok();
    }
}
