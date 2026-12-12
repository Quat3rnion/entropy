//! Windows DPAPI helpers (milestone W5 of the Windows port).
//!
//! CryptProtectData with the default scope binds a blob to the current user
//! account: another account on the same machine cannot open it, and the blob
//! is useless outside the user profile that created it. Only
//! CRYPTPROTECT_UI_FORBIDDEN is set, so an unwrap that cannot open never
//! blocks on a prompt.

use std::io;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    },
};

/// Tag that marks a key file whose body is a DPAPI-protected blob. A file
/// without the tag holds a pre-W5 raw 32-byte key, which the reader upgrades.
pub const KEY_FILE_TAG: &[u8] = b"ENTROPY-DPAPI-V1";

fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    }
}

/// The bytes a DPAPI-managed file holds: the tag, then the sealed payload.
pub(crate) fn wrap(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let mut payload = Vec::with_capacity(KEY_FILE_TAG.len() + bytes.len() + 4096);
    payload.extend_from_slice(KEY_FILE_TAG);
    payload.extend_from_slice(&protect(bytes)?);
    Ok(payload)
}

/// Seal `bytes` for the current user with DPAPI.
pub(crate) fn protect(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(bytes);
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let size = unsafe { output.cbData } as usize;
    let bytes = unsafe { std::slice::from_raw_parts(output.pbData, size) }.to_vec();
    unsafe {
        LocalFree(output.pbData.cast());
    }
    Ok(bytes)
}

/// Open a blob produced by `protect`. Fails for a blob sealed to another
/// user or machine; never prompts.
pub(crate) fn unprotect(secured: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(secured);
    let mut description: *mut u16 = std::ptr::null_mut();
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            &mut description,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let size = unsafe { output.cbData } as usize;
    let bytes = unsafe { std::slice::from_raw_parts(output.pbData, size) }.to_vec();
    unsafe {
        LocalFree(output.pbData.cast());
        if !description.is_null() {
            LocalFree(description.cast());
        }
    }
    Ok(bytes)
}
