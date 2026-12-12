//! Native Windows worker isolation (milestone W3 of the port).
//!
//! Choice: an AppContainer, not a restricted/lowbox token. The container is
//! the only primitive that gives a real filesystem and network boundary: its
//! token carries no user or group SID, so every file needs an explicit ACE
//! for the container SID, and the network exists only with the
//! INTERNET_CLIENT capability. A restricted token would be simpler but
//! coarser: it keeps the user's group SIDs, so anything readable by Users
//! stays readable, and it cannot gate the network at all.
//!
//! Every launch gets a unique profile SID, and every ACE it leaves behind
//! names that SID. A later or concurrent worker therefore inherits nothing:
//! no previously authorized project, no stale write path. Cleanup revokes
//! exactly those ACEs after the job terminates and deletes the profile, so
//! unrelated ACLs survive and nothing accumulates.
//!
//! The process tree is bounded by the W2 Job object
//! (JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE), attached at creation through the
//! JOB_LIST proc-thread attribute, so the whole tree is inside the job
//! before the first command runs and closing the job ends it.

use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::os::windows::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use std::sync::OnceLock;
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::{CloseHandle, LocalFree, HANDLE, STILL_ACTIVE, TRUE},
    Security::Authorization::{
        ConvertStringSidToSidW, GetNamedSecurityInfoW, SetNamedSecurityInfoW, SE_FILE_OBJECT,
    },
    Security::{
        AddAccessAllowedAceEx, AddAccessDeniedAceEx, GetLengthSid, InitializeAcl, ACL,
        ACL_REVISION, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, OBJECT_INHERIT_ACE, PSID,
        SECURITY_ATTRIBUTES, SID_AND_ATTRIBUTES,
    },
    Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_GENERIC_WRITE},
    System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess,
        InitializeProcThreadAttributeList, OpenProcess, TerminateProcess,
        UpdateProcThreadAttribute, CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT,
        PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        STARTF_USESTDHANDLES, STARTUPINFOEXW,
    },
};

use crate::windows_exec::Job;

/// Well-known INTERNET_CLIENT capability SID. With it the container has a
/// network endpoint; with no capability at all it has no network, including
/// loopback. PRIVATE_NETWORK is not needed: workers are clients, nothing
/// outside connects into them.
const INTERNET_CLIENT_SID: &str =
    "S-1-15-31-4168801171-2495441163-4144765868-3249255639-2656388886-2746522636-2847786350";

fn wide(text: &str) -> Vec<u16> {
    OsStrExt::encode_wide(Path::new(text).as_os_str())
        .chain(std::iter::once(0))
        .collect()
}

/// The parsed INTERNET_CLIENT capability SID, cached.
fn internet_client_sid() -> &'static [u8] {
    static SID: OnceLock<Vec<u8>> = OnceLock::new();
    SID.get_or_init(|| {
        let name: Vec<u16> = INTERNET_CLIENT_SID
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut raw: PSID = std::ptr::null_mut();
        if unsafe { ConvertStringSidToSidW(name.as_ptr(), &mut raw) } == 0 || raw.is_null() {
            return Vec::new();
        }
        let len = unsafe { GetLengthSid(raw) } as usize;
        let sid = unsafe { std::slice::from_raw_parts(raw.cast::<u8>(), len) }.to_vec();
        unsafe {
            LocalFree(raw.cast());
        }
        sid
    })
}

/// A per-launch AppContainer profile. The unique name gives every run its
/// own SID, so ACEs from earlier or concurrent runs name a dead identity.
/// Deleting the profile on cleanup removes the identity completely.
struct Profile {
    name: String,
    sid: Vec<u8>,
}

impl Profile {
    fn create() -> Result<Self, String> {
        let name = format!("entropy-{}", Uuid::new_v4().simple());
        let wide = wide(&name);
        let mut raw: PSID = std::ptr::null_mut();
        let status = unsafe {
            windows_sys::Win32::Security::Isolation::CreateAppContainerProfile(
                wide.as_ptr(),
                wide.as_ptr(),
                wide.as_ptr(),
                std::ptr::null(),
                0,
                &mut raw,
            )
        };
        if status != 0 || raw.is_null() {
            return Err(format!(
                "cannot create the worker AppContainer profile: HRESULT {status:#x}"
            ));
        }
        let len = unsafe { GetLengthSid(raw) } as usize;
        let sid = unsafe { std::slice::from_raw_parts(raw.cast::<u8>(), len) }.to_vec();
        unsafe {
            LocalFree(raw.cast());
        }
        Ok(Self { name, sid })
    }

    fn delete(&self) {
        let wide = wide(&self.name);
        unsafe {
            windows_sys::Win32::Security::Isolation::DeleteAppContainerProfile(wide.as_ptr());
        }
    }
}

/// The filesystem decision one path gets for the container SID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Decision {
    /// Read (read-only paths and traversal) or read-write, inheritable so
    /// files the worker creates keep working.
    Allow { write: bool },
    /// A mask: deny read and listing, inheritable, and strip every allow
    /// entry granted below it. Traversal stays allowed so later explicit
    /// binds under the mask remain reachable; deny wins over the inherited
    /// allow, so everything else below stays hidden.
    Mask,
}

/// How far a grant reaches below its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Walk {
    /// The path itself only.
    None,
    /// The path and its top-level entries, without recursing further.
    Top,
    /// The path and every entry below it.
    Full,
}

/// One filesystem grant of a run, applied and revoked in order.
#[derive(Debug, Clone)]
pub(crate) struct GrantItem {
    pub path: PathBuf,
    pub decision: Decision,
    pub walk: Walk,
    /// A subtree to leave ungranted during a walk; it is granted separately.
    pub skip: Option<PathBuf>,
}

impl GrantItem {
    pub(crate) const fn allow(path: PathBuf, write: bool, walk: Walk) -> Self {
        Self {
            path,
            decision: Decision::Allow { write },
            walk,
            skip: None,
        }
    }

    pub(crate) const fn mask(path: PathBuf) -> Self {
        Self {
            path,
            decision: Decision::Mask,
            walk: Walk::Full,
            skip: None,
        }
    }
}

/// Read a path's DACL and strip every ACE naming `sid`, keeping all other
/// entries and their order. An emptied DACL stays present and empty: a null
/// DACL would mean full access, the opposite of fail closed.
fn revoke_aces(path: &Path, sid: &[u8]) -> std::io::Result<()> {
    let name = wide(&path.to_string_lossy());
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: *mut std::ffi::c_void = std::ptr::null_mut();
    let status = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }
    if dacl.is_null() {
        return Ok(());
    }
    // Rebuild the ACL without the entries naming our SID.
    let acl = unsafe { &*dacl };
    let total = unsafe { std::slice::from_raw_parts(dacl.cast::<u8>(), acl.AclSize as usize) };
    let mut kept: Vec<u8> = Vec::with_capacity(total.len());
    kept.extend_from_slice(&total[..8]);
    let mut offset = 8usize;
    let mut count = 0u16;
    while offset + 8 <= total.len() {
        let ace_size = u16::from_le_bytes([total[offset + 2], total[offset + 3]]) as usize;
        if ace_size < 8 || offset + ace_size > total.len() {
            break;
        }
        let ace = &total[offset..offset + ace_size];
        // The SID starts after the 4-byte ACE header and the 4-byte mask.
        let sid_offset = 8;
        if sid_offset + 2 > ace.len() {
            break;
        }
        // The authoritative length is inside the SID itself: revision,
        // subauthority count, 6 authority bytes, then count u32 subauths.
        let sid_ptr = ace[sid_offset..].as_ptr();
        let subauthorities = unsafe { *sid_ptr.add(1) } as usize;
        let sid_end = unsafe { sid_ptr.add(8 + subauthorities * 4) };
        let ace_sid_len = sid_end as usize - sid_ptr as usize;
        let entry_sid = &ace[sid_offset..sid_offset + ace_sid_len];
        if entry_sid != sid {
            kept.extend_from_slice(ace);
            count += 1;
        }
        offset += ace_size;
    }
    // Fix the ACL header: AclSize at bytes 2-3 and AceCount at bytes 4-5.
    let new_size = kept.len() as u16;
    kept[2] = new_size as u8;
    kept[3] = (new_size >> 8) as u8;
    kept[4] = count as u8;
    kept[5] = (count >> 8) as u8;
    let status = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            kept.as_ptr().cast::<ACL>(),
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

/// Append one ACE for the container SID to the path's existing DACL, keeping
/// every other entry. The copy is padded so the append always fits.
fn append_ace(path: &Path, sid: &[u8], decision: Decision) -> std::io::Result<()> {
    let name = wide(&path.to_string_lossy());
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: *mut std::ffi::c_void = std::ptr::null_mut();
    let status = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }
    let mut buffer: Vec<u8> = if dacl.is_null() {
        vec![0; 64]
    } else {
        let acl = unsafe { &*dacl };
        let mut bytes =
            unsafe { std::slice::from_raw_parts(dacl.cast::<u8>(), acl.AclSize as usize) }.to_vec();
        bytes.resize(bytes.len() + 128, 0);
        bytes
    };
    unsafe {
        let acl = buffer.as_mut_ptr().cast::<ACL>();
        if dacl.is_null() {
            if InitializeAcl(acl, buffer.len() as u32, ACL_REVISION) == 0 {
                return Err(std::io::Error::last_os_error());
            }
            // A null DACL meant full access for everyone. Replace it with the
            // container entry plus the owner's full control, so the owner can
            // still read, modify and later revoke the DACL.
            if let Ok(owner) = crate::owner_only::current_user_sid() {
                if AddAccessAllowedAceEx(
                    acl,
                    ACL_REVISION,
                    OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE,
                    windows_sys::Win32::Storage::FileSystem::FILE_ALL_ACCESS,
                    owner.as_ptr() as PSID,
                ) == 0
                {
                    return Err(std::io::Error::last_os_error());
                }
            }
        } else {
            let size = unsafe { (*dacl).AclSize } as usize;
            std::ptr::copy_nonoverlapping(dacl.cast::<u8>(), acl.cast::<u8>(), size);
            (*acl).AclSize = buffer.len() as u16;
        }
        let (mask, denied) = match decision {
            Decision::Allow { write } => {
                let mask = if write {
                    FILE_GENERIC_READ | FILE_GENERIC_WRITE | FILE_GENERIC_EXECUTE
                } else {
                    FILE_GENERIC_READ | FILE_GENERIC_EXECUTE
                };
                (mask, false)
            }
            // A mask denies read and listing but not traversal, so an
            // explicit bind under it stays reachable.
            Decision::Mask => (FILE_GENERIC_READ, true),
        };
        // Both allow and mask entries inherit: the mask's inherited deny is
        // what hides the children an earlier walk allowed.
        let inherit = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;
        let sid_ptr = sid.as_ptr() as PSID;
        let added = if denied {
            AddAccessDeniedAceEx(acl, ACL_REVISION, inherit, mask, sid_ptr)
        } else {
            AddAccessAllowedAceEx(acl, ACL_REVISION, inherit, mask, sid_ptr)
        };
        if added == 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    let status = unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            buffer.as_ptr().cast::<ACL>(),
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return Err(std::io::Error::from_raw_os_error(status as i32));
    }
    Ok(())
}

/// Grant one path, walking per the item's mode and skipping the excluded
/// subtree.
fn apply_grant(item: &GrantItem, sid: &[u8]) -> std::io::Result<()> {
    match item.walk {
        Walk::None => append_ace(&item.path, sid, item.decision),
        Walk::Top => {
            append_ace(&item.path, sid, item.decision)?;
            if !item.path.is_dir() {
                return Ok(());
            }
            for entry in std::fs::read_dir(&item.path)?.flatten() {
                if item.skip.as_ref().is_some_and(|skip| entry.path() == *skip) {
                    continue;
                }
                append_ace(&entry.path(), sid, item.decision)?;
            }
            Ok(())
        }
        Walk::Full => {
            append_ace(&item.path, sid, item.decision)?;
            if !item.path.is_dir() {
                return Ok(());
            }
            let mut stack = vec![item.path.clone()];
            while let Some(dir) = stack.pop() {
                for entry in std::fs::read_dir(&dir)?.flatten() {
                    let path = entry.path();
                    if item
                        .skip
                        .as_ref()
                        .is_some_and(|skip| path == *skip || path.starts_with(skip))
                    {
                        continue;
                    }
                    append_ace(&path, sid, item.decision)?;
                    if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        stack.push(path);
                    }
                }
            }
            Ok(())
        }
    }
}

/// Revoke everything one grant item added: the walked entries first, then
/// the path itself. Best effort per path; a missing path is already clean.
fn revoke_grant(item: &GrantItem, sid: &[u8]) {
    match item.walk {
        Walk::None => {
            let _ = revoke_aces(&item.path, sid);
        }
        Walk::Top => {
            if let Ok(entries) = std::fs::read_dir(&item.path) {
                for entry in entries.flatten() {
                    let _ = revoke_aces(&entry.path(), sid);
                }
            }
            let _ = revoke_aces(&item.path, sid);
        }
        Walk::Full => {
            let mut stack = vec![item.path.clone()];
            while let Some(dir) = stack.pop() {
                if let Ok(entries) = std::fs::read_dir(&dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        let _ = revoke_aces(&path, sid);
                        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                            stack.push(path);
                        }
                    }
                }
            }
            let _ = revoke_aces(&item.path, sid);
        }
    }
}

/// The least-privilege system directories the interpreter chain needs: the
/// launch program's own directory, System32 and the .NET CLR directory.
/// Worker tools outside these stay unavailable to the container — least
/// privilege, and a tool that is not granted fails closed instead of running
/// with broader access than the run needs.
pub(crate) fn system_grants(program: &str) -> Vec<GrantItem> {
    let mut items = Vec::new();
    if let Some(dir) = Path::new(program).parent() {
        if !dir.as_os_str().is_empty() {
            items.push(GrantItem::allow(dir.to_path_buf(), false, Walk::Top));
        }
    }
    if let Some(root) = std::env::var_os("SystemRoot") {
        let root = PathBuf::from(root);
        for dir in [
            root.join("System32"),
            // Windows PowerShell resolves as a relative name through App
            // Paths; its modules load at runtime, so its directory needs the
            // grant even though the parent of the bare name is empty.
            root.join("System32/WindowsPowerShell/v1.0"),
            root.join("Microsoft.NET/Framework64/v4.0.30319"),
        ] {
            if dir.is_dir() && !items.iter().any(|item| item.path == dir) {
                items.push(GrantItem::allow(dir, false, Walk::Top));
            }
        }
    }
    items
}

/// Quote one command-line argument with the Windows rules, for the raw
/// CreateProcessW command line the std::process::Command layer cannot build.
fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.chars().any(|c| c == ' ' || c == '\t' || c == '"') {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.push_str(&"\\".repeat(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.push_str(&"\\".repeat(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.push_str(&"\\".repeat(backslashes * 2));
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::quote_arg;

    #[test]
    fn quoting_follows_the_windows_command_line_rules() {
        assert_eq!(quote_arg("plain"), "plain");
        assert_eq!(quote_arg("with space"), "\"with space\"");
        assert_eq!(quote_arg("trailing\\"), "\"trailing\\\\\"");
        assert_eq!(quote_arg("a\"b"), "\"a\\\"b\"");
        assert_eq!(quote_arg(""), "\"\"");
    }
}

/// Everything a launch must undo after its job terminates: revoke the exact
/// ACEs, remove the private tree, delete the profile.
struct Cleanup {
    profile: Profile,
    grants: Vec<GrantItem>,
    private: Option<PathBuf>,
}

impl Cleanup {
    fn finish(&mut self) {
        for item in &self.grants {
            revoke_grant(item, &self.profile.sid);
        }
        if let Some(dir) = &self.private {
            let _ = std::fs::remove_dir_all(dir);
        }
        self.profile.delete();
    }
}

/// The Windows stand-in for `std::process::Child`. The confined launch needs
/// raw CreateProcessW for the proc-thread attributes, and std offers no way
/// to build a Child from raw handles; this covers the surface the ACP,
/// language-server and MCP callers use. Dropping it closes the job (the
/// tree dies), then revokes the exact grants and deletes the profile.
pub(crate) struct ConfinedChild {
    pub stdin: Option<ConfinedChildStdin>,
    pub stdout: Option<ConfinedChildStdout>,
    pub stderr: Option<ConfinedChildStderr>,
    pid: u32,
    /// A process handle kept open so the exit code stays readable after the
    /// process dies, and available for kill.
    process: Option<HANDLE>,
    job: Option<Job>,
    cleanup: Option<Cleanup>,
}

// The handles are only touched through `&mut self` on one thread at a time,
// and the callers move the child between threads (the ACP transport, the
// language-server cache), exactly as they do with a std process.
unsafe impl Send for ConfinedChild {}
unsafe impl Sync for ConfinedChild {}

/// The stdin end of a confined child, standing in for `ChildStdin`.
pub(crate) struct ConfinedChildStdin(std::fs::File);
/// The stdout end of a confined child, standing in for `ChildStdout`.
pub(crate) struct ConfinedChildStdout(std::fs::File);
/// The stderr end of a confined child, standing in for `ChildStderr`.
pub(crate) struct ConfinedChildStderr(std::fs::File);

impl std::io::Write for ConfinedChildStdin {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf)
    }
    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.0.write_all(buf)
    }
    fn write_vectored(&mut self, bufs: &[std::io::IoSlice<'_>]) -> std::io::Result<usize> {
        self.0.write_vectored(bufs)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl std::io::Read for ConfinedChildStdout {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
    fn read_vectored(&mut self, bufs: &mut [std::io::IoSliceMut<'_>]) -> std::io::Result<usize> {
        self.0.read_vectored(bufs)
    }
}

impl std::io::Read for ConfinedChildStderr {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.0.read(buf)
    }
    fn read_vectored(&mut self, bufs: &mut [std::io::IoSliceMut<'_>]) -> std::io::Result<usize> {
        self.0.read_vectored(bufs)
    }
}

impl From<ChildStdin> for ConfinedChildStdin {
    fn from(value: ChildStdin) -> Self {
        Self(std::fs::File::from(
            std::os::windows::io::OwnedHandle::from(value),
        ))
    }
}

impl From<ChildStdout> for ConfinedChildStdout {
    fn from(value: ChildStdout) -> Self {
        Self(std::fs::File::from(
            std::os::windows::io::OwnedHandle::from(value),
        ))
    }
}

impl From<ChildStderr> for ConfinedChildStderr {
    fn from(value: ChildStderr) -> Self {
        Self(std::fs::File::from(
            std::os::windows::io::OwnedHandle::from(value),
        ))
    }
}

impl ConfinedChild {
    /// Wrap a process the std layer spawned (the unconfined arm), so both
    /// arms of `Sandbox::spawn` return one type on Windows.
    pub(crate) fn from_std(mut child: Child) -> std::io::Result<Self> {
        let pid = child.id();
        let process = unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                0,
                pid,
            )
        };
        if process.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self {
            stdin: child.stdin.take().map(ConfinedChildStdin::from),
            stdout: child.stdout.take().map(ConfinedChildStdout::from),
            stderr: child.stderr.take().map(ConfinedChildStderr::from),
            pid,
            process: Some(process),
            job: None,
            cleanup: None,
        })
    }

    pub fn id(&self) -> u32 {
        self.pid
    }

    /// The exit code once the process has ended, `None` while it runs.
    fn exited(&self) -> Option<u32> {
        let handle = self.process?;
        let mut code = 0u32;
        if unsafe { GetExitCodeProcess(handle, &mut code) } == 0 {
            return None;
        }
        (code != STILL_ACTIVE as u32).then_some(code)
    }

    pub fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        Ok(self.exited().map(ExitStatusExt::from_raw))
    }

    pub fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        loop {
            if let Some(code) = self.exited() {
                return Ok(ExitStatusExt::from_raw(code));
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    pub fn kill(&mut self) -> std::io::Result<()> {
        let handle = self
            .process
            .ok_or(std::io::Error::other("no process handle"))?;
        if unsafe { TerminateProcess(handle, 1) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for ConfinedChild {
    fn drop(&mut self) {
        // Closing the last job handle ends every process still inside it,
        // so the revocation below cannot race a live writer.
        if let Some(mut job) = self.job.take() {
            job.close();
        }
        if let Some(handle) = self.process.take() {
            unsafe {
                CloseHandle(handle);
            }
        }
        if let Some(mut cleanup) = self.cleanup.take() {
            cleanup.finish();
        }
    }
}

/// One built confined invocation, ready to apply and launch. Building it
/// touches no ACL and spawns nothing, so the admission plan and the launch
/// share one source of truth.
pub(crate) struct ConfinedWorker {
    program: String,
    args: Vec<String>,
    script: Option<String>,
    root: PathBuf,
    /// The environment allowlist, in order, exactly as the block encodes it.
    env: Vec<(String, String)>,
    grants: Vec<GrantItem>,
    network: bool,
    network_notice: &'static str,
    /// Wall-clock limit the `timeout` wrapper imposed, if any.
    deadline: Option<std::time::Instant>,
    /// The private home/temp root, created at launch and removed at cleanup.
    private: Option<PathBuf>,
}

impl ConfinedWorker {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        program: String,
        args: Vec<String>,
        script: Option<String>,
        root: PathBuf,
        env: Vec<(String, String)>,
        grants: Vec<GrantItem>,
        network: bool,
        network_notice: &'static str,
        deadline: Option<std::time::Instant>,
        private: Option<PathBuf>,
    ) -> Self {
        Self {
            program,
            args,
            script,
            root,
            env,
            grants,
            network,
            network_notice,
            deadline,
            private,
        }
    }

    /// Apply the grants and launch the worker inside the AppContainer and
    /// the Job object. Any failure revokes what was already applied and
    /// deletes the profile, so a refused run leaves nothing behind.
    pub(crate) fn launch(self) -> Result<Worker, String> {
        let profile = Profile::create()?;
        let mut cleanup = Cleanup {
            profile,
            grants: Vec::new(),
            private: self.private.clone(),
        };
        // The private root is created first; the root grant below passes the
        // entry on to the directories created inside it after the grants.
        if let Some(dir) = &self.private {
            std::fs::create_dir_all(dir).map_err(|err| {
                cleanup_snapshot(&mut cleanup);
                format!("create {}: {err}", dir.display())
            })?;
        }
        for item in &self.grants {
            // A mask strips the allows below it before it denies.
            if item.decision == Decision::Mask {
                let mut stack = vec![item.path.clone()];
                while let Some(dir) = stack.pop() {
                    if let Ok(entries) = std::fs::read_dir(&dir) {
                        for entry in entries.flatten() {
                            let _ = revoke_aces(&entry.path(), &cleanup.profile.sid);
                            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                                stack.push(entry.path());
                            }
                        }
                    }
                }
            }
            apply_grant(item, &cleanup.profile.sid).map_err(|err| {
                cleanup_snapshot(&mut cleanup);
                format!("grant {}: {err}", item.path.display())
            })?;
            cleanup.grants.push(item.clone());
        }
        // The private subdirectories are created after the root grant, so
        // they inherit the container's access entry.
        if let Some(dir) = &self.private {
            for sub in [
                dir.join("home"),
                dir.join("home/AppData"),
                dir.join("home/AppData/Local"),
            ] {
                std::fs::create_dir_all(&sub).map_err(|err| {
                    cleanup_snapshot(&mut cleanup);
                    format!("create {}: {err}", sub.display())
                })?;
            }
        }
        let sid = cleanup.profile.sid.clone();
        let mut job = Job::create().map_err(|err| {
            cleanup_snapshot(&mut cleanup);
            format!("create job object: {err}")
        })?;
        // Three inherited pipes stand in for the std handles.
        let inherit = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: TRUE,
        };
        let mut pipes = [(std::ptr::null_mut(), std::ptr::null_mut()); 3];
        for (index, pair) in pipes.iter_mut().enumerate() {
            let ok = unsafe {
                windows_sys::Win32::System::Pipes::CreatePipe(&mut pair.0, &mut pair.1, &inherit, 0)
            };
            if ok == 0 {
                let err = std::io::Error::last_os_error();
                close_pipes(&pipes);
                job.close();
                cleanup_snapshot(&mut cleanup);
                return Err(format!("create pipe {}: {err}", index));
            }
        }
        // The child reads stdin from pipes[0].0 and writes stdout/stderr to
        // pipes[1].1 and pipes[2].1; the parent keeps the write end of
        // stdin and the read ends of the other two.
        let (stdin_write, stdout_read, stderr_read) = (pipes[0].1, pipes[1].0, pipes[2].0);
        // The environment block: KEY=VALUE pairs, NUL separated, with a
        // final extra NUL, encoded UTF-16 for CREATE_UNICODE_ENVIRONMENT.
        let mut block: Vec<u16> = Vec::new();
        for (name, value) in &self.env {
            block.extend(name.encode_utf16());
            block.push(b'=' as u16);
            block.extend(value.encode_utf16());
            block.push(0);
        }
        block.push(0);
        // The attribute list carries the container identity, the job and
        // the explicit inherited-handle list.
        let mut size = 0usize;
        let _ = unsafe { InitializeProcThreadAttributeList(std::ptr::null_mut(), 3, 0, &mut size) };
        let mut list_buffer = vec![0u8; size];
        let list = list_buffer.as_mut_ptr().cast();
        if unsafe { InitializeProcThreadAttributeList(list, 3, 0, &mut size) } == 0 {
            let err = std::io::Error::last_os_error();
            close_pipes(&pipes);
            job.close();
            cleanup_snapshot(&mut cleanup);
            return Err(format!("initialize attribute list: {err}"));
        }
        let mut capabilities: Vec<SID_AND_ATTRIBUTES> = Vec::new();
        if self.network {
            let client = internet_client_sid();
            if client.is_empty() {
                close_pipes(&pipes);
                job.close();
                cleanup_snapshot(&mut cleanup);
                return Err("the INTERNET_CLIENT capability SID could not be parsed".into());
            }
            capabilities.push(SID_AND_ATTRIBUTES {
                Sid: client.as_ptr() as PSID,
                Attributes: 0,
            });
        }
        let mut security = windows_sys::Win32::Security::SECURITY_CAPABILITIES {
            AppContainerSid: sid.as_ptr() as PSID,
            Capabilities: capabilities.as_mut_ptr().cast(),
            CapabilityCount: capabilities.len() as u32,
            Reserved: 0,
        };
        if unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES
                    as usize,
                (&mut security as *mut windows_sys::Win32::Security::SECURITY_CAPABILITIES).cast(),
                std::mem::size_of::<windows_sys::Win32::Security::SECURITY_CAPABILITIES>(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        } == 0
        {
            let err = std::io::Error::last_os_error();
            close_pipes(&pipes);
            job.close();
            cleanup_snapshot(&mut cleanup);
            return Err(format!("set security capabilities: {err}"));
        }
        // PROC_THREAD_ATTRIBUTE_JOB_LIST takes a plain array of job handles:
        // a count-prefixed struct reads back as garbage handles and the
        // launch dies with ERROR_INVALID_HANDLE.
        let mut jobs = [job.0];
        if unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
                jobs.as_mut_ptr().cast(),
                std::mem::size_of_val(&jobs),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        } == 0
        {
            let err = std::io::Error::last_os_error();
            close_pipes(&pipes);
            job.close();
            cleanup_snapshot(&mut cleanup);
            return Err(format!("set job list: {err}"));
        }
        // The explicit inherited-handle list: with bInheritHandles the child
        // would otherwise inherit every inheritable handle of the controller,
        // so the list names exactly the three stdio ends the startup info
        // passes and nothing else.
        let mut inheritable = [pipes[0].0, pipes[1].1, pipes[2].1];
        if unsafe {
            UpdateProcThreadAttribute(
                list,
                0,
                windows_sys::Win32::System::Threading::PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                inheritable.as_mut_ptr().cast(),
                std::mem::size_of_val(&inheritable),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        } == 0
        {
            let err = std::io::Error::last_os_error();
            close_pipes(&pipes);
            job.close();
            cleanup_snapshot(&mut cleanup);
            return Err(format!("set handle list: {err}"));
        }
        let mut startup = STARTUPINFOEXW::default();
        startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = pipes[0].0;
        startup.StartupInfo.hStdOutput = pipes[1].1;
        startup.StartupInfo.hStdError = pipes[2].1;
        startup.lpAttributeList = list;
        let mut command_line = quote_arg(&self.program);
        for arg in &self.args {
            command_line.push(' ');
            command_line.push_str(&quote_arg(arg));
        }
        // CreateProcessW may rewrite the command line in place, so the
        // UTF-16 buffer it points at must stay mutable until the call ends.
        let mut command_line: Vec<u16> = command_line
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut info = PROCESS_INFORMATION::default();
        let root_wide = wide(&self.root.to_string_lossy());
        let ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                command_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                TRUE,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                block.as_ptr().cast(),
                root_wide.as_ptr(),
                (&mut startup as *mut STARTUPINFOEXW).cast(),
                &mut info,
            )
        };
        // The failure reason must be read before the cleanup calls below:
        // CloseHandle and DeleteProcThreadAttributeList overwrite the
        // thread's last-error value.
        let launch_error = if ok == 0 {
            Some(std::io::Error::last_os_error())
        } else {
            None
        };
        unsafe {
            DeleteProcThreadAttributeList(list);
            // Close the parent copies of the ends the child owns, or the
            // readers never see EOF.
            CloseHandle(pipes[0].0);
            CloseHandle(pipes[1].1);
            CloseHandle(pipes[2].1);
            CloseHandle(info.hThread);
        }
        if let Some(err) = launch_error {
            // The child never started: the parent's pipe ends die with the
            // error, and the job and grants are revoked as usual.
            unsafe {
                CloseHandle(stdin_write);
                CloseHandle(stdout_read);
                CloseHandle(stderr_read);
            }
            job.close();
            cleanup_snapshot(&mut cleanup);
            return Err(format!("cannot start confined worker: {err}"));
        }
        let stdin = unsafe { std::fs::File::from_raw_handle(stdin_write) };
        let stdout = unsafe { std::fs::File::from_raw_handle(stdout_read) };
        let stderr = unsafe { std::fs::File::from_raw_handle(stderr_read) };
        let child = ConfinedChild {
            stdin: Some(ConfinedChildStdin(stdin)),
            stdout: Some(ConfinedChildStdout(stdout)),
            stderr: Some(ConfinedChildStderr(stderr)),
            pid: info.dwProcessId,
            process: Some(info.hProcess),
            job: Some(job),
            cleanup: Some(cleanup),
        };
        Ok(Worker {
            child: Some(child),
            deadline: self.deadline,
            script: self.script,
            network_notice: self.network_notice,
        })
    }
}

/// Revoke what a failed launch already applied, then delete the profile.
fn cleanup_snapshot(cleanup: &mut Cleanup) {
    let grants = std::mem::take(&mut cleanup.grants);
    let private = cleanup.private.take();
    for item in &grants {
        revoke_grant(item, &cleanup.profile.sid);
    }
    if let Some(dir) = &private {
        let _ = std::fs::remove_dir_all(dir);
    }
    cleanup.profile.delete();
}

/// Close every pipe handle that exists. A failed `CreatePipe` leaves its
/// outputs null, and a launch that gives up must not leak the handles of
/// the pipes it did create.
fn close_pipes(pipes: &[(HANDLE, HANDLE)]) {
    for &(read, write) in pipes {
        if !read.is_null() {
            unsafe {
                CloseHandle(read);
            }
        }
        if !write.is_null() {
            unsafe {
                CloseHandle(write);
            }
        }
    }
}

/// A launched confined worker: the child and the report the run owes about
/// the network. The child carries the cleanup: dropping it revokes the
/// grants and deletes the profile after the job ends.
pub(crate) struct Worker {
    child: Option<ConfinedChild>,
    deadline: Option<std::time::Instant>,
    script: Option<String>,
    network_notice: &'static str,
}

impl Worker {
    /// Run the probe child to completion and require a clean exit. Dropping
    /// the child cleans the grants and the profile up.
    pub(crate) fn probe(mut self) -> Result<(), String> {
        let mut child = self.child.take().expect("the worker child");
        let status = child
            .wait()
            .map_err(|err| format!("probe cannot run: {err}"))?;
        drop(child);
        if status.success() {
            Ok(())
        } else {
            Err(format!("probe exited with {status}"))
        }
    }

    /// Feed the script (when there is one), run to completion, and report
    /// the output and the interruption reason. The collector closes the
    /// job; dropping the child then revokes the exact grants and deletes
    /// the profile.
    pub(crate) fn output(
        mut self,
        cancellation: Option<&crate::subagents::Cancellation>,
        permit: Option<&crate::resource_guard::Permit>,
    ) -> Result<crate::sandbox::WorkerOutput, String> {
        let mut child = self.child.take().expect("the worker child");
        if let Some(script) = self.script.as_deref() {
            write_script(child.stdin.take(), script);
        }
        let job = child.job.take();
        let (output, interrupted) =
            collect_confined(&mut child, cancellation, permit, self.deadline, job)
                .map_err(|err| format!("cannot run confined worker: {err}"))?;
        drop(child);
        Ok(crate::sandbox::WorkerOutput {
            output,
            unconfined: None,
            interrupted,
            network_notice: self.network_notice,
        })
    }

    /// Hand the child to a caller that keeps it (the ACP and language-server
    /// paths). Its drop ends the tree and cleans up, like the Linux
    /// die-with-parent semantics.
    pub(crate) fn spawn(mut self) -> Result<ConfinedChild, String> {
        let mut child = self.child.take().expect("the worker child");
        if let Some(script) = self.script.as_deref() {
            write_script(child.stdin.take(), script);
        }
        Ok(child)
    }
}

/// Feed a script to the child's standard input from its own thread; the
/// child sees EOF when the writer drops the pipe.
fn write_script(stdin: Option<ConfinedChildStdin>, script: &str) {
    let Some(mut stdin) = stdin else { return };
    let script = script.to_string();
    std::thread::spawn(move || {
        let _ = stdin.write_all(script.as_bytes());
    });
}

/// Run a confined child to completion while watching for stop, cancel,
/// timeout and the resource guard. Closing the job ends the whole tree, so
/// the reader threads see their pipes close.
fn collect_confined(
    child: &mut ConfinedChild,
    cancellation: Option<&crate::subagents::Cancellation>,
    permit: Option<&crate::resource_guard::Permit>,
    deadline: Option<std::time::Instant>,
    mut job: Option<Job>,
) -> std::io::Result<(std::process::Output, Option<&'static str>)> {
    use crate::resource_guard::{HOLD_TIMEOUT, STOP_GRACE_SECONDS};
    let mut reason = None;
    let mut timed_out = false;
    let (mut stdout, mut stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    std::thread::scope(|scope| {
        let output = scope.spawn(move || {
            let mut buf = Vec::new();
            stdout.read_to_end(&mut buf).map(|_| buf)
        });
        let errors = scope.spawn(move || {
            let mut buf = Vec::new();
            stderr.read_to_end(&mut buf).map(|_| buf)
        });
        let mut terminating = None;
        let mut resource_checked = std::time::Instant::now();
        let status = loop {
            // A descendant can still hold the pipes after the worker exits.
            // Keep the child unreaped until both pipes close, so a steer can
            // still end its tree while there is work left.
            if output.is_finished() && errors.is_finished() {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
            }
            let now = std::time::Instant::now();
            if let Some(deadline) = deadline {
                if terminating.is_none() && now >= deadline {
                    // The `timeout` wrapper's wall-clock limit. Ending the job
                    // kills the whole tree with this exit code, matching the
                    // coreutils convention the Unix wrapper already produces.
                    if let Some(job) = &job {
                        job.terminate(crate::windows_exec::TIMEOUT_EXIT_CODE);
                    }
                    let _ = child.kill();
                    break child.wait()?;
                }
            }
            let canceled = cancellation.and_then(crate::subagents::Cancellation::reason);
            if terminating.is_none() {
                let resource_stop = if permit.is_some() && now >= resource_checked {
                    resource_checked = now + std::time::Duration::from_millis(100);
                    permit.and_then(|permit| permit.stop_reason())
                } else {
                    None
                };
                if let Some(message) = canceled.or(resource_stop) {
                    timed_out = message == HOLD_TIMEOUT;
                    reason = (!timed_out).then_some(message);
                    if permit.is_some() && canceled.is_none() {
                        terminating =
                            Some(now + std::time::Duration::from_secs(STOP_GRACE_SECONDS));
                    } else {
                        terminating = Some(now);
                    }
                }
            }
            if terminating.is_some_and(|until| now >= until) {
                if let Some(job) = &job {
                    // Stop and cancel end the whole tree here, not just the
                    // top process. The exit code is irrelevant; the caller
                    // reports the cancellation reason.
                    job.terminate(1);
                }
                let _ = child.kill();
                break child.wait()?;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        if let Some(job) = &mut job {
            // Closing the last job handle ends any descendant still alive, so
            // the reader threads below see their pipes close.
            job.close();
        }
        std::io::Result::Ok((
            std::process::Output {
                status: if timed_out {
                    crate::sandbox::hold_timeout_status(status)
                } else {
                    status
                },
                stdout: output.join().unwrap()?,
                stderr: errors.join().unwrap()?,
            },
            reason,
        ))
    })
}
