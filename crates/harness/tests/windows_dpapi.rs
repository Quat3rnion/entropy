//! Windows-only checks for DPAPI-protected controller keys (milestone W5 of
//! the Windows port). The blob is verified independently of the harness:
//! CryptUnprotectData runs directly on the file bytes, and the migration is
//! checked by pre-seeding a plain pre-W5 key.
#![cfg(windows)]

use harness::dpapi_seam::KEY_FILE_TAG;
use harness::hosts_seam::{key_file, with_plain_key};
use harness::owner_only_seam::{create_dir, create_private, is_owner_only};
use harness::secret_store::{EncryptedSecret, SecretStore};
use std::io::Write;
use std::path::PathBuf;
use uuid::Uuid;
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::Cryptography::{CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB},
};

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("entropy-dpapi-{name}-{}", Uuid::new_v4()));
    create_dir(&root, false).expect("create the temp root");
    root
}

/// Open the DPAPI blob in `bytes` as the account this test runs under,
/// independently of the harness.
fn unprotect(bytes: &[u8]) -> Vec<u8> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: bytes.len() as u32,
        pbData: bytes.as_ptr().cast_mut(),
    };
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
    assert_ne!(
        ok,
        0,
        "CryptUnprotectData failed: {}",
        std::io::Error::last_os_error()
    );
    let out = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
    unsafe {
        LocalFree(output.pbData.cast());
        if !description.is_null() {
            LocalFree(description.cast());
        }
    }
    out
}

#[test]
fn key_file_is_dpapi_wrapped_and_round_trips_secrets() {
    let root = temp_root("wrap");
    let store = SecretStore::open(&root).unwrap();
    let plaintext = "dpapi-round-trip-credential";
    let encrypted = store.encrypt(plaintext).unwrap();
    drop(store);

    let key_path = root.join("secret.key");
    let bytes = std::fs::read(&key_path).unwrap();
    assert!(
        bytes.starts_with(KEY_FILE_TAG),
        "secret.key must carry the DPAPI tag, not the raw key"
    );
    assert!(
        bytes.len() > KEY_FILE_TAG.len() + 32,
        "secret.key must hold a DPAPI blob, not 32 raw bytes"
    );
    assert!(
        is_owner_only(&key_path).expect("the ACL check must run"),
        "secret.key must be owner-only"
    );
    let key = unprotect(&bytes[KEY_FILE_TAG.len()..]);
    assert_eq!(
        key.len(),
        32,
        "the DPAPI blob must hold the 32-byte data key"
    );

    let reopened = SecretStore::open(&root).unwrap();
    assert_eq!(reopened.decrypt(&encrypted).unwrap(), plaintext);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn plain_pre_w5_key_is_accepted_and_upgraded_in_place() {
    let root = temp_root("migrate");
    let key_path = root.join("secret.key");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = create_private(&key_path, &mut options).expect("seed the plain key");
    let raw: Vec<u8> = (0..32u8).collect();
    file.write_all(&raw).unwrap();
    file.sync_all().unwrap();
    drop(file);

    let store = SecretStore::open(&root).expect("a pre-W5 key must still open");
    let plaintext = "migrated-credential";
    let encrypted = store.encrypt(plaintext).unwrap();
    drop(store);

    let bytes = std::fs::read(&key_path).unwrap();
    assert!(
        bytes.starts_with(KEY_FILE_TAG),
        "the plain key must be upgraded to a DPAPI blob in place"
    );
    assert_eq!(
        unprotect(&bytes[KEY_FILE_TAG.len()..]),
        raw,
        "the upgrade must preserve the exact key bytes"
    );

    let reopened = SecretStore::open(&root).unwrap();
    assert_eq!(reopened.decrypt(&encrypted).unwrap(), plaintext);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn managed_ssh_key_is_wrapped_and_unwrapped_without_persistent_plaintext() {
    let root = temp_root("ssh");
    let key_path = root.join("id_ed25519");
    let pem = b"-----BEGIN OPENSSH PRIVATE KEY-----\nfixture-material\n-----END OPENSSH PRIVATE KEY-----\n";
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = create_private(&key_path, &mut options).expect("seed the plaintext key");
    file.write_all(pem).unwrap();
    file.sync_all().unwrap();
    drop(file);

    // Validation of a managed copy upgrades a pre-W5 plaintext key in place.
    let validated = key_file(&root, "id_ed25519").expect("the seeded key must validate");
    let bytes = std::fs::read(&validated).unwrap();
    assert!(
        bytes.starts_with(KEY_FILE_TAG),
        "the managed key must be DPAPI-wrapped at rest"
    );
    assert_eq!(
        unprotect(&bytes[KEY_FILE_TAG.len()..]),
        pem,
        "the wrap must preserve the exact key bytes"
    );
    assert!(is_owner_only(&validated).expect("the ACL check must run"));

    // Consumption materialises the plaintext only for the duration of the
    // call: the client never sees the wrapped file, and no temp file remains.
    let entries_before = std::fs::read_dir(&root).unwrap().count();
    let seen = with_plain_key(&validated, |plain| {
        assert_ne!(
            plain,
            validated.as_path(),
            "the client must read a materialised copy, not the wrapped file"
        );
        std::fs::read(plain).unwrap()
    })
    .expect("the managed key must unwrap");
    assert_eq!(seen, pem, "the client must see the exact key bytes");
    let entries_after = std::fs::read_dir(&root).unwrap().count();
    assert_eq!(
        entries_before, entries_after,
        "no plaintext temp file may persist after the run"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn external_keys_are_passed_through_untouched() {
    let root = temp_root("external");
    let key_path = root.join("user_key");
    let pem = b"-----BEGIN OPENSSH PRIVATE KEY-----\nexternal-fixture\n-----END OPENSSH PRIVATE KEY-----\n";
    std::fs::write(&key_path, pem).unwrap();

    // A key outside the managed folder is not validated, not wrapped, and
    // handed to the caller exactly as it is.
    let seen = with_plain_key(&key_path, |plain| {
        assert_eq!(plain, key_path.as_path());
        std::fs::read(plain).unwrap()
    })
    .expect("the external key must pass through");
    assert_eq!(seen, pem);
    let bytes = std::fs::read(&key_path).unwrap();
    assert!(
        !bytes.starts_with(KEY_FILE_TAG),
        "an external key must never be rewritten"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn environment_key_bypasses_dpapi_without_writing_a_file() {
    const CASE: &str = "ENTROPY_WINDOWS_DPAPI_TEST_CASE";
    if let Ok(case) = std::env::var(CASE) {
        assert_eq!(case, "env");
        // Known AES-256-GCM result for a zero key, zero nonce, and empty
        // plaintext; the same vector m20 uses for the Linux path.
        let encrypted = EncryptedSecret {
            algorithm: "AES-256-GCM".into(),
            nonce: "00".repeat(12),
            ciphertext: "530f8afbc74536b9a963b4f1c4cb738b".into(),
        };
        let root = temp_root("env");
        let store = SecretStore::open(&root).unwrap();
        assert_eq!(store.decrypt(&encrypted).unwrap(), "");
        assert!(
            !root.join("secret.key").exists(),
            "the environment key must bypass the file and write nothing"
        );
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "environment_key_bypasses_dpapi_without_writing_a_file",
        ])
        .env(CASE, "env")
        .env("ENTROPY_SECRET_KEY", "00".repeat(32))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "environment key case failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}
