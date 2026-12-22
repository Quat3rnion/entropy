//! Files and directories that only the controller user can read, from the
//! moment they exist.
use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;

/// Create a directory and its missing parents with mode 0700.
pub(crate) fn dir_all(path: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Call `op` with a path to `socket` that fits in a Unix socket address, which
/// holds 107 bytes. A longer path goes through an open handle of its directory,
/// so the socket stays where it is, with the directory's own protection.
#[cfg(target_os = "linux")]
pub(crate) fn with_socket_path<T>(
    socket: &Path,
    op: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::OpenOptionsExt;
    if socket.as_os_str().len() <= 107 {
        return op(socket);
    }
    let (Some(directory), Some(name)) = (socket.parent(), socket.file_name()) else {
        return op(socket);
    };
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
        .open(directory)?;
    let short = std::path::PathBuf::from(format!("/proc/self/fd/{}", handle.as_raw_fd()));
    // The handle stays open until `op` returns.
    op(&short.join(name))
}

/// A directory that this user owns and that nobody else can enter or write. A
/// shared parent can hold a directory that another user made first.
pub(crate) fn owned_dir(path: &Path) -> Result<(), String> {
    dir_all(path).map_err(|e| format!("{}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta =
            std::fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        // SAFETY: geteuid has no preconditions.
        let user = unsafe { libc::geteuid() };
        if !meta.is_dir() || meta.uid() != user || meta.mode() & 0o077 != 0 {
            return Err(format!(
                "{} must be a directory of the current user with mode 0700 (chmod 700).",
                path.display()
            ));
        }
    }
    Ok(())
}

fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Create or truncate a file with mode 0600.
pub(crate) fn create(path: &Path) -> io::Result<File> {
    options().write(true).create(true).truncate(true).open(path)
}

/// Open a file for append, and create it with mode 0600.
pub(crate) fn append(path: &Path) -> io::Result<File> {
    options().append(true).create(true).open(path)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_directory_that_others_can_write_is_refused() {
        let dir = crate::types::scratch_root().join(format!("owned-{}", uuid::Uuid::new_v4()));
        owned_dir(&dir).unwrap();
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(owned_dir(&dir).is_err());
    }

    #[test]
    fn a_directory_that_others_can_enter_is_refused() {
        for mode in [0o750, 0o705, 0o710] {
            let dir =
                crate::types::scratch_root().join(format!("entered-{}", uuid::Uuid::new_v4()));
            owned_dir(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode)).unwrap();
            assert!(owned_dir(&dir).is_err(), "{mode:o}");
        }
    }
}
