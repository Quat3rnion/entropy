//! Windows-only checks for the owner-only helper in
//! `crates/harness/src/owner_only.rs`. The DACL is verified independently
//! of the helper: read back with GetNamedSecurityInfoW, and with icacls.
#![cfg(windows)]

use harness::owner_only_seam::{create_dir, create_private, current_user_sid, is_owner_only};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use windows_sys::Win32::{
    Foundation::{LocalFree, ERROR_SUCCESS},
    Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
    Security::{ACL, DACL_SECURITY_INFORMATION, SECURITY_DESCRIPTOR, SE_DACL_PROTECTED},
    System::SystemServices::ACCESS_ALLOWED_ACE_TYPE,
};

/// Full control for one account: FILE_ALL_ACCESS.
const FULL_CONTROL: u32 = 0x001F_01FF;
/// ACL header: revision, reserved, size, ACE count, reserved.
const ACL_HEADER: usize = 8;
/// ACE header plus access mask: type, flags, size, mask.
const ACE_HEADER: usize = 8;

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "entropy-owner-only-{name}-{}",
        uuid::Uuid::new_v4()
    ));
    create_dir(&root, false).expect("create the temp root");
    root
}

/// Read an object's DACL and descriptor control bits, independently of the
/// helper: copy the bytes before freeing the descriptor that owns them.
fn describe(path: &Path) -> (Vec<u8>, u16) {
    let name: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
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
    assert_eq!(
        status,
        ERROR_SUCCESS,
        "GetNamedSecurityInfoW failed for {}",
        path.display()
    );
    let control = if descriptor.is_null() {
        0
    } else {
        unsafe { (*descriptor.cast::<SECURITY_DESCRIPTOR>()).Control }
    };
    let bytes = if dacl.is_null() {
        Vec::new()
    } else {
        unsafe {
            let acl = &*dacl;
            std::slice::from_raw_parts((acl as *const ACL).cast::<u8>(), acl.AclSize as usize)
                .to_vec()
        }
    };
    unsafe {
        LocalFree(descriptor);
    }
    (bytes, control)
}

/// A protected DACL blocks inheritance from the parent. A plain child file
/// inherits the same owner-only access without that protection bit.
fn assert_owner_only(path: &Path, protected: bool) {
    let (dacl, control) = describe(path);
    assert_eq!(
        control & SE_DACL_PROTECTED != 0,
        protected,
        "{}: unexpected DACL protection",
        path.display()
    );
    assert!(dacl.len() >= ACL_HEADER, "{}: no DACL", path.display());
    assert_eq!(
        u16::from_le_bytes([dacl[4], dacl[5]]),
        1,
        "{}: expected exactly one ACE",
        path.display()
    );
    let ace = &dacl[ACL_HEADER..];
    assert!(ace.len() >= ACE_HEADER, "{}: truncated ACE", path.display());
    assert_eq!(
        ace[0],
        ACCESS_ALLOWED_ACE_TYPE as u8,
        "{}: the ACE must be an allow entry",
        path.display()
    );
    let mask = u32::from_le_bytes([ace[4], ace[5], ace[6], ace[7]]);
    assert_eq!(
        mask,
        FULL_CONTROL,
        "{}: the ACE must grant full control",
        path.display()
    );
    let user = current_user_sid().expect("read the current user SID");
    let ace_size = u16::from_le_bytes([ace[2], ace[3]]) as usize;
    assert!(
        ace_size >= ACE_HEADER + user.len() && ace_size <= ace.len(),
        "{}: ACE size does not fit the user SID",
        path.display()
    );
    assert_eq!(
        &ace[ACE_HEADER..ACE_HEADER + user.len()],
        user.as_slice(),
        "{}: the ACE must name the current user",
        path.display()
    );
    assert!(
        is_owner_only(path).expect("the helper check must run"),
        "{}: the helper must report the path owner-only",
        path.display()
    );
}

/// The current account name as icacls prints it, from the environment the
/// operating system sets for the session.
fn current_user_name() -> String {
    std::env::var("USERNAME").expect("USERNAME is set on Windows")
}

/// Run icacls and assert the printed permissions name only the current
/// user.
fn assert_icacls_lists_only_current_user(path: &Path) {
    let output = Command::new("icacls")
        .arg(path)
        .output()
        .expect("run icacls");
    assert!(
        output.status.success(),
        "icacls failed for {}",
        path.display()
    );
    let text = String::from_utf8_lossy(&output.stdout);
    let line = text
        .lines()
        .find(|line| line.starts_with(&path.display().to_string()))
        .unwrap_or_else(|| panic!("icacls printed no line for {}: {text}", path.display()));
    // The line is "<path> <principal>:<permissions> ..."; drop the path.
    let permissions = &line[path.display().to_string().len()..];
    let user = current_user_name();
    assert!(
        permissions.contains(&format!("{user}:")),
        "icacls must list the current user: {text}"
    );
    for forbidden in ["Administrators", "Everyone", "SYSTEM", "Users", "NULL"] {
        assert!(
            !permissions.contains(forbidden),
            "icacls must not list {forbidden}: {text}"
        );
    }
}

#[test]
fn private_directory_is_owner_only_and_protected() {
    let root = temp_root("dir");
    let dir = root.join("private");
    create_dir(&dir, false).expect("create the private dir");
    assert_owner_only(&dir, true);
    assert_icacls_lists_only_current_user(&dir);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn private_file_is_born_owner_only_and_protected() {
    let root = temp_root("file");
    let dir = root.join("private");
    create_dir(&dir, false).expect("create the private dir");
    let file = dir.join("secret.bin");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    create_private(&file, &mut options).expect("create the private file");
    assert_owner_only(&file, true);
    assert_icacls_lists_only_current_user(&file);
    // CREATE_NEW must refuse an existing file, as the Unix create_new path does.
    let mut again = std::fs::OpenOptions::new();
    again.write(true).create_new(true);
    let error = create_private(&file, &mut again).expect_err("the file must not be replaced");
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn file_created_inside_a_private_dir_inherits_owner_only() {
    let root = temp_root("inherit");
    let dir = root.join("private");
    create_dir(&dir, false).expect("create the private dir");
    // A plain create must inherit the private folder's entry, not the
    // folder's parents' default access.
    let file = dir.join("inherited.bin");
    std::fs::File::create(&file).expect("create inside the private dir");
    assert_owner_only(&dir, true);
    assert_owner_only(&file, false);
    assert_icacls_lists_only_current_user(&file);
    let _ = std::fs::remove_dir_all(&root);
}
