//! Owner-only state files and directories for the controller.
//!
//! Unix keeps the modes it always used: files 0600 and directories 0700.
//! Windows has no POSIX mode bits. There, an owner-only object gets a DACL
//! with exactly one access entry: full control for the account the
//! controller process runs as, with inheritance from the parent removed.
//! A directory also lets children inherit that entry, so a private state
//! folder stays private.

use std::io;
use std::path::Path;

/// The POSIX mode a private file gets on Unix.
#[cfg(unix)]
pub(crate) const FILE_MODE: u32 = 0o600;
/// The POSIX mode a private directory gets on Unix.
#[cfg(unix)]
pub(crate) const DIR_MODE: u32 = 0o700;

/// Create a directory that only the current user can access. Unix applies
/// mode 0700 exactly as before. Windows creates the directory first and
/// replaces its DACL right after; the window is safe because the directory
/// is empty at that moment, the ACL is in place before any child file is
/// created, and the entry is inheritable, so children born afterwards are
/// private too.
pub fn create_dir(path: &Path, recursive: bool) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(recursive);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(DIR_MODE);
    }
    builder.create(path)?;
    #[cfg(windows)]
    windows::grant_owner_only(path, true)?;
    Ok(())
}

/// Create or open a file that only the current user can access, never
/// truncating it. Unix applies mode 0600 at creation, exactly as a direct
/// `OpenOptions::mode` call did; `options` must carry `create(true)` with
/// `truncate(false)`. Windows ignores `options` and creates or opens the
/// file with an owner-only security descriptor, so the file is born
/// private and no process can hold a broader handle during creation.
pub fn open_private(path: &Path, options: &mut std::fs::OpenOptions) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(FILE_MODE);
        options.open(path)
    }
    #[cfg(windows)]
    {
        let _ = options;
        windows::create_private_file(path, false)
    }
}

/// Create a new file that only the current user can access; the file must
/// not exist yet. Unix applies mode 0600 at creation; `options` must carry
/// `create_new(true)`. Windows creates the file with CREATE_NEW and an
/// owner-only security descriptor; an existing file fails with
/// `ErrorKind::AlreadyExists`, as it does on Unix.
pub fn create_private(
    path: &Path,
    options: &mut std::fs::OpenOptions,
) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(FILE_MODE);
        options.open(path)
    }
    #[cfg(windows)]
    {
        let _ = options;
        windows::create_private_file(path, true)
    }
}

/// Whether an existing path is owner-only: exactly one access entry that
/// names the account the controller process runs as, with full control, and
/// nothing else. Windows only; Unix callers keep their own mode, owner, and
/// link-count checks.
#[cfg(windows)]
pub fn is_owner_only(path: &Path) -> io::Result<bool> {
    windows::is_owner_only(path)
}

/// The SID of the account the controller process runs as, taken from its
/// process token. An elevated process would otherwise name
/// BUILTIN\Administrators as the object owner; the state must stay private
/// for the user, not for a group the process happens to run under.
#[cfg(windows)]
pub fn current_user_sid() -> io::Result<Vec<u8>> {
    windows::current_user_sid()
}

#[cfg(windows)]
mod windows {
    use std::ffi;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::path::Path;
    use std::ptr;
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, LocalFree, ERROR_SUCCESS, FALSE, GENERIC_READ, GENERIC_WRITE,
            INVALID_HANDLE_VALUE, TRUE,
        },
        Security::Authorization::{GetNamedSecurityInfoW, SetNamedSecurityInfoW, SE_FILE_OBJECT},
        Security::{
            AddAccessAllowedAceEx, GetLengthSid, GetTokenInformation, InitializeAcl,
            InitializeSecurityDescriptor, MakeSelfRelativeSD, SetSecurityDescriptorDacl, TokenUser,
            ACL, ACL_REVISION, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION,
            OBJECT_INHERIT_ACE, PROTECTED_DACL_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES,
            SECURITY_DESCRIPTOR, SE_DACL_PROTECTED, TOKEN_QUERY,
        },
        Storage::FileSystem::{
            CreateFileW, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, OPEN_ALWAYS,
        },
        System::SystemServices::{ACCESS_ALLOWED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    /// Full control for the current user: FILE_ALL_ACCESS, the file generic
    /// rights plus delete, read control, write DAC, and synchronize.
    const FULL_CONTROL: u32 = 0x001F_01FF;
    /// ACL header: revision, reserved, size, ACE count, reserved.
    const ACL_HEADER: usize = 8;
    /// ACE header plus access mask: type, flags, size, mask.
    const ACE_HEADER: usize = 8;

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    /// Copy a serialized SID out of a buffer the caller owns.
    fn copy_sid(sid: PSID) -> Vec<u8> {
        let len = unsafe { GetLengthSid(sid) } as usize;
        unsafe { std::slice::from_raw_parts(sid.cast::<u8>(), len) }.to_vec()
    }

    /// The SID of the account the process token identifies.
    pub(super) fn current_user_sid() -> io::Result<Vec<u8>> {
        let mut token = ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == FALSE {
            return Err(io::Error::last_os_error());
        }
        // Ask for the buffer size first; the call fails with
        // ERROR_INSUFFICIENT_BUFFER but fills in the length needed.
        let mut length = 0u32;
        unsafe { GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut length) };
        if length == 0 {
            unsafe {
                CloseHandle(token);
            }
            return Err(io::Error::last_os_error());
        }
        let mut buffer = vec![0u8; length as usize];
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                length,
                &mut length,
            )
        };
        unsafe {
            CloseHandle(token);
        }
        if ok == FALSE {
            return Err(io::Error::last_os_error());
        }
        // TOKEN_USER starts with SID_AND_ATTRIBUTES, whose first field is
        // the SID pointer; copy only the SID bytes out of the buffer.
        let sid = unsafe { (buffer.as_ptr() as *const PSID).read_unaligned() };
        if sid.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the process token carries no user SID",
            ));
        }
        Ok(copy_sid(sid))
    }

    /// Build an ACL with one access entry: full control for `user`. The
    /// buffer is a Vec<u32>, so the ACL header and the ACE inside it are
    /// DWORD aligned as the Windows ACL format requires. A directory entry
    /// is inheritable, so children born in the folder are private too.
    fn build_acl(user: &[u8], directory: bool) -> io::Result<Vec<u32>> {
        // ACL header + ACE header and mask + SID, rounded up to DWORDs.
        let needed = ACL_HEADER + ACE_HEADER + user.len();
        let mut buffer = vec![0u32; needed.div_ceil(4)];
        let acl = buffer.as_mut_ptr().cast::<ACL>();
        if unsafe { InitializeAcl(acl, needed as u32, ACL_REVISION) } == FALSE {
            return Err(io::Error::last_os_error());
        }
        let flags = if directory {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            0
        };
        if unsafe {
            AddAccessAllowedAceEx(
                acl,
                ACL_REVISION,
                flags,
                FULL_CONTROL,
                user.as_ptr() as *mut ffi::c_void,
            )
        } == FALSE
        {
            return Err(io::Error::last_os_error());
        }
        Ok(buffer)
    }

    /// A SECURITY_ATTRIBUTES carrying a present, non-defaulted, owner-only
    /// DACL for `user`, for CreateFileW and CreateDirectoryW. The returned
    /// buffers must outlive the attributes.
    fn owner_only_attributes(
        user: &[u8],
        directory: bool,
    ) -> io::Result<(Vec<u32>, Vec<u8>, SECURITY_ATTRIBUTES)> {
        let acl = build_acl(user, directory)?;
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        if unsafe {
            InitializeSecurityDescriptor(
                (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                SECURITY_DESCRIPTOR_REVISION,
            )
        } == FALSE
        {
            return Err(io::Error::last_os_error());
        }
        if unsafe {
            SetSecurityDescriptorDacl(
                (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                TRUE,
                acl.as_ptr().cast::<ACL>(),
                FALSE,
            )
        } == FALSE
        {
            return Err(io::Error::last_os_error());
        }
        // Record that the DACL does not inherit from the parent.
        descriptor.Control |= SE_DACL_PROTECTED;
        // A created object needs a self-relative descriptor; ask
        // MakeSelfRelativeSD for the size first, then fill the buffer.
        let mut length = 0u32;
        unsafe {
            MakeSelfRelativeSD(
                (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                ptr::null_mut(),
                &mut length,
            )
        };
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut relative = vec![0u8; length as usize];
        if unsafe {
            MakeSelfRelativeSD(
                (&mut descriptor as *mut SECURITY_DESCRIPTOR).cast(),
                relative.as_mut_ptr().cast(),
                &mut length,
            )
        } == FALSE
        {
            return Err(io::Error::last_os_error());
        }
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: relative.as_mut_ptr().cast::<ffi::c_void>(),
            bInheritHandle: FALSE,
        };
        Ok((acl, relative, attributes))
    }

    /// Create or open a file with an owner-only security descriptor, so it
    /// is born private and no process can hold a broader handle during the
    /// creation window. Access and sharing match what std uses; `exclusive`
    /// maps to CREATE_NEW instead of OPEN_ALWAYS, and an existing file then
    /// fails with ERROR_ALREADY_EXISTS, which std reports as
    /// `ErrorKind::AlreadyExists`, as on Unix.
    pub(super) fn create_private_file(path: &Path, exclusive: bool) -> io::Result<std::fs::File> {
        let user = current_user_sid()?;
        let (_acl, _descriptor, attributes) = owner_only_attributes(&user, false)?;
        let name = wide(path);
        let disposition = if exclusive { CREATE_NEW } else { OPEN_ALWAYS };
        let handle = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes,
                disposition,
                FILE_ATTRIBUTE_NORMAL,
                ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { std::fs::File::from_raw_handle(handle) })
    }

    /// Read an object's current DACL as an owned copy. The descriptor owns
    /// the ACL bytes, so copy them before freeing it, on every path.
    fn read_dacl(path: &Path) -> io::Result<Vec<u8>> {
        let name = wide(path);
        let mut dacl: *mut ACL = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        let status = unsafe {
            GetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut dacl,
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        let bytes = if status == ERROR_SUCCESS && !dacl.is_null() {
            unsafe {
                let acl = &*dacl;
                std::slice::from_raw_parts((acl as *const ACL).cast::<u8>(), acl.AclSize as usize)
                    .to_vec()
            }
        } else {
            Vec::new()
        };
        unsafe {
            LocalFree(descriptor);
        }
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(bytes)
    }

    /// One access entry, of type allow, with full control, naming `user`.
    fn owner_only_dacl(dacl: &[u8], user: &[u8]) -> bool {
        if user.is_empty() || dacl.len() < ACL_HEADER {
            return false;
        }
        if u16::from_le_bytes([dacl[4], dacl[5]]) != 1 {
            return false;
        }
        let ace = &dacl[ACL_HEADER..];
        if ace.len() < ACE_HEADER || ace[0] != ACCESS_ALLOWED_ACE_TYPE as u8 {
            return false;
        }
        let ace_size = u16::from_le_bytes([ace[2], ace[3]]) as usize;
        if ace_size < ACE_HEADER + user.len() || ace_size > ace.len() {
            return false;
        }
        let mask = u32::from_le_bytes([ace[4], ace[5], ace[6], ace[7]]);
        if mask != FULL_CONTROL {
            return false;
        }
        &ace[ACE_HEADER..ACE_HEADER + user.len()] == user
    }

    /// Whether an existing path carries only the owner-only access entry.
    pub(super) fn is_owner_only(path: &Path) -> io::Result<bool> {
        let user = current_user_sid()?;
        let dacl = read_dacl(path)?;
        Ok(owner_only_dacl(&dacl, &user))
    }

    /// Replace the DACL of an existing object with the owner-only entry.
    /// Inheritance from the parent is removed; a directory also passes the
    /// entry on to the children it contains.
    pub(super) fn grant_owner_only(path: &Path, directory: bool) -> io::Result<()> {
        let user = current_user_sid()?;
        let acl = build_acl(&user, directory)?;
        let name = wide(path);
        let status = unsafe {
            SetNamedSecurityInfoW(
                name.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                acl.as_ptr().cast::<ACL>(),
                ptr::null_mut(),
            )
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        Ok(())
    }
}
