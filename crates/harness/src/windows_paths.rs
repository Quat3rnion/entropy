//! Handle-safe path operations for workspace checkpoints (milestone W6 of
//! the Windows port).
//!
//! The Unix checkpoint code resolves every path through a chain of directory
//! descriptors opened with O_NOFOLLOW, so a symlink or a swapped directory
//! cannot redirect a read or a write. This module provides the same
//! guarantees natively, with no path-based fallback: every child and leaf is
//! opened by `NtCreateFile` with `RootDirectory` set to the pinned parent
//! handle and `FILE_OPEN_REPARSE_POINT`, so the walk never re-resolves a
//! path and a reparse point (junction, symlink, mount point) is refused
//! instead of followed. A leaf is replaced by `FILE_RENAME_INFORMATION`
//! against the pinned parent handle — the rename resolves inside that
//! directory's namespace, exactly like `renameat` — so a path swapped after
//! validation cannot move the replacement, and neither a symlink nor a hard
//! link at the destination can redirect a write into another file.

use std::ffi::OsStr;
use std::io::{self, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use windows_sys::Wdk::{
    Foundation::OBJECT_ATTRIBUTES,
    Storage::FileSystem::{
        FileRenameInformation, NtCreateFile, NtSetInformationFile, FILE_RENAME_INFORMATION,
        FILE_SYNCHRONOUS_IO_NONALERT,
    },
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, RtlNtStatusToDosError, SetHandleInformation, GENERIC_READ, GENERIC_WRITE,
        HANDLE, HANDLE_FLAG_INHERIT, UNICODE_STRING,
    },
    Storage::FileSystem::{
        FileBasicInfo, FileDispositionInfo, GetFileInformationByHandleEx,
        SetFileInformationByHandle, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, SYNCHRONIZE,
    },
    System::Pipes::CreatePipe,
};

/// Full control is not needed anywhere here; the constants above are the
/// whole vocabulary. The reparse refusal uses one error kind for every
/// "this path is not a plain object I will touch" case, so callers see one
/// class of failure.
fn refused(what: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("refusing a reparse point: {what}"),
    )
}

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// NT create dispositions and options (winnt.h values).
const NT_FILE_OPEN: u32 = 1;
const NT_FILE_CREATE: u32 = 2;
const NT_FILE_OPEN_IF: u32 = 3;
const NT_FILE_DIRECTORY_FILE: u32 = 0x1;
const NT_FILE_OPEN_REPARSE_POINT: u32 = 0x00200000;

fn validate_leaf(name: &OsStr) -> io::Result<()> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.encode_wide().count() > 255
        || name
            .as_encoded_bytes()
            .iter()
            .any(|b| matches!(b, 0 | b'/' | b'\\' | b':'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid path component",
        ));
    }
    Ok(())
}

/// Open one component without following reparse points.
fn create_handle(
    dir: HANDLE,
    name: &OsStr,
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
) -> io::Result<HANDLE> {
    validate_leaf(name)?;
    let mut encoded = wide(name);
    let bytes = (encoded.len() - 1) * 2;
    let mut object_name = UNICODE_STRING {
        Length: bytes as u16,
        MaximumLength: (bytes + 2) as u16,
        Buffer: encoded.as_mut_ptr(),
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: dir,
        ObjectName: &mut object_name,
        Attributes: windows_sys::Win32::Foundation::OBJ_CASE_INSENSITIVE,
        ..Default::default()
    };
    let mut status_block = IO_STATUS_BLOCK::default();
    let mut handle = HANDLE::default();
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE | windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES,
            &attributes,
            &mut status_block,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            share,
            disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT,
            std::ptr::null(),
            0,
        )
    };
    if status < 0 {
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(status) } as i32,
        ));
    }
    Ok(handle)
}

/// The basic attributes of an open handle.
fn basic_info(handle: HANDLE) -> io::Result<FILE_BASIC_INFO> {
    let mut info = FILE_BASIC_INFO::default();
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            (&mut info as *mut FILE_BASIC_INFO).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn is_reparse(handle: HANDLE) -> io::Result<bool> {
    Ok(basic_info(handle)?.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}

/// A directory pinned by handle. `path` is the tracked absolute path of the
/// same directory; it is only used where Windows has no handle-native
/// alternative (creating symlinks) and to read a symlink target, never to
/// resolve an object for a write.
pub struct Dir {
    handle: OwnedHandle,
    path: PathBuf,
}

impl Dir {
    /// Open the workspace root: a real directory, never a reparse point.
    pub fn open_root(path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(SHARE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if !handle.metadata()?.is_dir() || is_reparse(handle.as_raw_handle())? {
            return Err(refused("the workspace root"));
        }
        Ok(Self {
            handle: handle.into(),
            path: path.to_path_buf(),
        })
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            handle: self.handle.try_clone()?,
            path: self.path.clone(),
        })
    }

    /// Open a child directory relative to this handle: the walk never
    /// re-resolves the tracked path, so a swap between components cannot
    /// move it. `create` opens or makes the directory (one atomic call, no
    /// check-then-act); a reparse point component is always refused.
    pub fn open_child(&self, name: &OsStr, create: bool) -> io::Result<Self> {
        let disposition = if create {
            NT_FILE_OPEN_IF
        } else {
            NT_FILE_OPEN
        };
        let handle = create_handle(
            self.handle.as_raw_handle(),
            name,
            0,
            SHARE,
            disposition,
            NT_FILE_OPEN_REPARSE_POINT | NT_FILE_DIRECTORY_FILE,
        )?;
        if is_reparse(handle)? {
            unsafe { CloseHandle(handle) };
            return Err(refused(name.to_string_lossy()));
        }
        Ok(Self {
            handle: unsafe { OwnedHandle::from_raw_handle(handle) },
            path: self.path.join(name),
        })
    }

    /// Whether this directory holds an entry named `name`, without following
    /// anything. The nested-worktree probe: a `.git` entry means the path
    /// runs through another Git worktree, which the snapshot must not enter.
    pub fn has_entry(&self, name: &OsStr) -> io::Result<bool> {
        match create_handle(
            self.handle.as_raw_handle(),
            name,
            0,
            SHARE,
            NT_FILE_OPEN,
            NT_FILE_OPEN_REPARSE_POINT,
        ) {
            Ok(handle) => {
                unsafe { CloseHandle(handle) };
                Ok(true)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// The tracked absolute path of this directory.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// What a leaf read returned: file bytes, or a symlink target.
#[derive(Debug)]
pub enum Leaf {
    File(Vec<u8>),
    Symlink(PathBuf),
}

/// Read the leaf `name` inside `dir` relative to the pinned handle, without
/// following reparse points. A missing leaf is `Ok(None)`. A symlink yields
/// its target; a junction or any other reparse point is refused. A directory
/// is refused. The file bytes are capped at `limit` (reading `limit + 1`
/// bytes is an error).
pub fn read_leaf(dir: &Dir, name: &OsStr, limit: u64) -> io::Result<Option<Leaf>> {
    let handle = match create_handle(
        dir.handle.as_raw_handle(),
        name,
        GENERIC_READ,
        SHARE,
        NT_FILE_OPEN,
        NT_FILE_OPEN_REPARSE_POINT,
    ) {
        Ok(handle) => handle,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if is_reparse(handle)? {
        unsafe { CloseHandle(handle) };
        let absolute = dir.path.join(name);
        let meta = std::fs::symlink_metadata(&absolute)?;
        if meta.file_type().is_symlink() {
            return Ok(Some(Leaf::Symlink(std::fs::read_link(&absolute)?)));
        }
        return Err(refused(name.to_string_lossy()));
    }
    if basic_info(handle)?.FileAttributes & FILE_ATTRIBUTE_DIRECTORY != 0 {
        unsafe { CloseHandle(handle) };
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "path is not a file",
        ));
    }
    let mut file = unsafe { std::fs::File::from_raw_handle(handle) };
    let mut bytes = Vec::new();
    use std::io::Read;
    let read = std::io::Read::by_ref(&mut file)
        .take(limit + 1)
        .read_to_end(&mut bytes);
    if let Err(err) = read {
        return Err(err);
    }
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "file exceeds the snapshot limit",
        ));
    }
    Ok(Some(Leaf::File(bytes)))
}

/// What a leaf write restores: file bytes, a symlink target, or removal.
pub enum Content<'a> {
    File(&'a [u8]),
    Symlink(&'a Path),
}

/// Replace the leaf `name` inside `dir` with `content`, or remove it when
/// `content` is `None`. Both run against the pinned parent handle: a file is
/// written to a fresh temp name and renamed over the old entry by
/// `FILE_RENAME_INFORMATION` with `RootDirectory` set, so the rename resolves
/// inside the pinned directory's namespace — a path swapped after validation
/// cannot move it, and the old entry (and any hard link to it) keeps its
/// bytes. Do not remove an existing entry to create a link by path.
pub fn write_leaf(dir: &Dir, name: &OsStr, content: Option<Content<'_>>) -> io::Result<()> {
    validate_leaf(name)?;
    match content {
        None => {
            let handle = create_handle(
                dir.handle.as_raw_handle(),
                name,
                windows_sys::Win32::Storage::FileSystem::DELETE,
                SHARE,
                NT_FILE_OPEN,
                NT_FILE_OPEN_REPARSE_POINT,
            )?;
            let info = FILE_DISPOSITION_INFO { DeleteFile: true };
            let ok = unsafe {
                SetFileInformationByHandle(
                    handle,
                    FileDispositionInfo,
                    (&info as *const FILE_DISPOSITION_INFO).cast(),
                    std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
                )
            };
            unsafe { CloseHandle(handle) };
            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }
        Some(Content::Symlink(_)) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows checkpoint restore cannot safely create symbolic links",
        )),
        Some(Content::File(bytes)) => {
            let temp = format!(".entropy-restore-{}", uuid::Uuid::new_v4());
            let temp_name = OsStr::new(&temp);
            let handle = create_handle(
                dir.handle.as_raw_handle(),
                temp_name,
                GENERIC_WRITE | DELETE,
                0,
                NT_FILE_CREATE,
                NT_FILE_OPEN_REPARSE_POINT,
            )?;
            let mut file = unsafe { std::fs::File::from_raw_handle(handle) };
            let result = file.write_all(bytes);
            let renamed = result.and_then(|()| {
                let name_wide = wide(name);
                let name_bytes = (name_wide.len() - 1) * 2;
                let offset = std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName);
                let size =
                    (offset + name_bytes + 2).max(std::mem::size_of::<FILE_RENAME_INFORMATION>());
                let mut buffer = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
                let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
                unsafe {
                    (*info).Anonymous.ReplaceIfExists = true;
                    (*info).RootDirectory = dir.handle.as_raw_handle();
                    (*info).FileNameLength = name_bytes as u32;
                    std::ptr::copy_nonoverlapping(
                        name_wide.as_ptr().cast::<u8>(),
                        info.cast::<u8>().add(offset),
                        name_bytes + 2,
                    );
                }
                let mut io_status = IO_STATUS_BLOCK::default();
                let status = unsafe {
                    NtSetInformationFile(
                        handle,
                        &mut io_status,
                        buffer.as_ptr().cast(),
                        size as u32,
                        FileRenameInformation,
                    )
                };
                if status < 0 {
                    Err(io::Error::from_raw_os_error(
                        unsafe { RtlNtStatusToDosError(status) } as i32,
                    ))
                } else {
                    Ok(())
                }
            });
            if renamed.is_err() {
                let info = FILE_DISPOSITION_INFO { DeleteFile: true };
                unsafe {
                    SetFileInformationByHandle(
                        handle,
                        FileDispositionInfo,
                        std::ptr::from_ref(&info).cast(),
                        std::mem::size_of_val(&info) as u32,
                    );
                }
            }
            drop(file);
            renamed
        }
    }
}

/// Which end of an anonymous pipe the child process receives.
pub enum PipeEnd {
    Read,
    Write,
}

/// Create an anonymous pipe for the CDP transport (W6 of the Windows port).
/// Returns the parent end as a file, for the pump threads, and the child end
/// as a raw handle carrying the inherit flag: CreateProcess duplicates it
/// into the child, and its numeric value goes into
/// `--remote-debugging-io-pipes`. The parent end stays non-inheritable, so
/// no unrelated process can reach our side of the pipe.
pub fn anonymous_pipe(child: PipeEnd) -> io::Result<(std::fs::File, HANDLE)> {
    let mut read = HANDLE::default();
    let mut write = HANDLE::default();
    if unsafe { CreatePipe(&mut read, &mut write, std::ptr::null(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let (parent, child_handle) = match child {
        PipeEnd::Read => (write, read),
        PipeEnd::Write => (read, write),
    };
    if unsafe { SetHandleInformation(child_handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) } == 0
    {
        let err = io::Error::last_os_error();
        unsafe {
            CloseHandle(read);
            CloseHandle(write);
        }
        return Err(err);
    }
    Ok((
        unsafe { std::fs::File::from_raw_handle(parent) },
        child_handle,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Storage::FileSystem::CreateSymbolicLinkW;

    fn temp(name: &str) -> PathBuf {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let root = std::env::temp_dir().join(format!("w6-{name}-{}", &id[..8]));
        std::fs::create_dir_all(&root).expect("create the temp root");
        root
    }

    #[test]
    fn a_reparse_root_is_refused() {
        let root = temp("junction-root");
        let real = root.join("real");
        std::fs::create_dir(&real).expect("create real");
        let link = root.join("link");
        if !unsafe {
            CreateSymbolicLinkW(
                wide(link.as_os_str()).as_ptr(),
                wide(real.as_os_str()).as_ptr(),
                1,
            )
        } {
            eprintln!("reparse root not_run: links need developer mode or admin");
            std::fs::remove_dir_all(&root).ok();
            return;
        }
        assert!(Dir::open_root(&real).is_ok());
        assert!(
            Dir::open_root(&link).is_err(),
            "a reparse point root must be refused"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_replacement_never_touches_the_other_hard_link() {
        let root = temp("hardlink");
        let file = root.join("a.txt");
        std::fs::write(&file, "new\n").expect("write a");
        let other = root.join("b.txt");
        let link_wide = wide(other.as_os_str());
        let target_wide = wide(file.as_os_str());
        assert!(
            unsafe {
                windows_sys::Win32::Storage::FileSystem::CreateHardLinkW(
                    link_wide.as_ptr(),
                    target_wide.as_ptr(),
                    std::ptr::null(),
                )
            } != 0
        );
        let dir = Dir::open_root(&root).expect("open root");
        write_leaf(
            &dir,
            OsStr::new("a.txt"),
            Some(Content::File(b"restored\n")),
        )
        .expect("replace a");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "restored\n");
        assert_eq!(
            std::fs::read_to_string(&other).unwrap(),
            "new\n",
            "the hard link must keep the bytes it pointed at"
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_symlink_leaf_reads_as_its_target() {
        let root = temp("symlink-leaf");
        let target = root.join("target.txt");
        std::fs::write(&target, "bytes\n").expect("write target");
        let link = root.join("link.txt");
        if !unsafe {
            CreateSymbolicLinkW(
                wide(link.as_os_str()).as_ptr(),
                wide(target.as_os_str()).as_ptr(),
                0,
            )
        } {
            eprintln!("symlink leaf not_run: links need developer mode or admin");
            std::fs::remove_dir_all(&root).ok();
            return;
        }
        let dir = Dir::open_root(&root).expect("open root");
        match read_leaf(&dir, OsStr::new("link.txt"), 1024).expect("read leaf") {
            Some(Leaf::Symlink(path)) => assert_eq!(path, target),
            other => panic!("expected the symlink target, got {other:?}"),
        }
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_missing_leaf_is_none_and_a_directory_is_refused() {
        let root = temp("missing");
        let dir = Dir::open_root(&root).expect("open root");
        assert!(read_leaf(&dir, OsStr::new("gone.txt"), 1024)
            .expect("read")
            .is_none());
        std::fs::create_dir(root.join("sub")).expect("create sub");
        assert!(read_leaf(&dir, OsStr::new("sub"), 1024).is_err());
        std::fs::remove_dir_all(&root).ok();
    }
}
