use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;

use harness::secret_store::{EncryptedSecret, SecretStore};
use uuid::Uuid;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        Self(PathBuf::from("/arboretum").join(format!("entropy-m20-secret-{}", Uuid::new_v4())))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn encrypts_and_decrypts_inline_credentials() {
    let scratch = Scratch::new();
    let store = SecretStore::open(&scratch.0).unwrap();
    let plaintext = "provider-key-for-round-trip";

    let encrypted = store.encrypt(plaintext).unwrap();

    assert_eq!(store.decrypt(&encrypted).unwrap(), plaintext);
}

#[test]
fn encrypts_repeated_plaintext_with_distinct_nonces() {
    let scratch = Scratch::new();
    let store = SecretStore::open(&scratch.0).unwrap();

    let first = store.encrypt("same-key").unwrap();
    let second = store.encrypt("same-key").unwrap();

    for record in [&first, &second] {
        assert_eq!(record.nonce.len(), 24);
        assert!(record.nonce.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
    assert_ne!(first.nonce, second.nonce);
    assert_ne!(first.ciphertext, second.ciphertext);
}

#[test]
fn rejects_tampered_and_malformed_records() {
    let scratch = Scratch::new();
    let store = SecretStore::open(&scratch.0).unwrap();
    let mut encrypted = store.encrypt("do-not-echo-this-credential").unwrap();
    let changed = if encrypted.ciphertext.starts_with('0') {
        "1"
    } else {
        "0"
    };
    encrypted.ciphertext.replace_range(..1, changed);
    assert_eq!(
        store.decrypt(&encrypted).unwrap_err(),
        "Secret authentication failed"
    );

    encrypted.ciphertext = "0".into();
    assert_eq!(
        store.decrypt(&encrypted).unwrap_err(),
        "Secret ciphertext is not valid hex"
    );
    encrypted.ciphertext = "ab".into();
    assert!(store.decrypt(&encrypted).unwrap_err().contains("too short"));

    encrypted.nonce = "zz".into();
    assert_eq!(
        store.decrypt(&encrypted).unwrap_err(),
        "Secret nonce is not valid hex"
    );
    encrypted.nonce = "00".into();
    assert_eq!(
        store.decrypt(&encrypted).unwrap_err(),
        "Secret nonce must be 12 bytes"
    );
    encrypted.algorithm = "unknown".into();
    assert_eq!(
        store.decrypt(&encrypted).unwrap_err(),
        "Unsupported secret encryption algorithm"
    );
}

#[test]
fn reopens_private_key_file_without_persisting_plaintext() {
    let scratch = Scratch::new();
    let plaintext = "key-with-non-hex-characters";
    let encrypted = SecretStore::open(&scratch.0)
        .unwrap()
        .encrypt(plaintext)
        .unwrap();
    let key_path = scratch.0.join("secret.key");
    let key_before = fs::read(&key_path).unwrap();

    assert_eq!(
        fs::metadata(&key_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(key_before.len(), 32);
    assert!(!key_before
        .windows(plaintext.len())
        .any(|bytes| bytes == plaintext.as_bytes()));
    let json = serde_json::to_string(&encrypted).unwrap();
    assert!(!json.contains(plaintext));
    let persisted = serde_json::from_str(&json).unwrap();

    let reopened = SecretStore::open(&scratch.0).unwrap();
    assert_eq!(reopened.decrypt(&persisted).unwrap(), plaintext);
    assert_eq!(fs::read(key_path).unwrap(), key_before);
}

#[test]
fn concurrent_openers_use_the_same_new_key() {
    let scratch = Scratch::new();
    let start = std::sync::Barrier::new(4);
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    SecretStore::open(&scratch.0).unwrap()
                })
            })
            .collect();
        let stores: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        let encrypted = stores[0].encrypt("concurrent-key").unwrap();
        for store in &stores {
            assert_eq!(store.decrypt(&encrypted).unwrap(), "concurrent-key");
        }
    });
}

#[test]
fn redacts_all_but_the_last_four_characters() {
    assert_eq!(SecretStore::redact("secret1234"), "****1234");
    assert_eq!(SecretStore::redact("secret\u{00e9}123"), "****\u{00e9}123");
    assert_eq!(SecretStore::redact("1234"), "****");
    assert_eq!(SecretStore::redact("12"), "****");
    assert_eq!(SecretStore::redact(""), "****");
}

#[test]
fn accepts_hex_and_base64_environment_keys_without_writing_a_file() {
    const CASE: &str = "ENTROPY_M20_SECRET_TEST_CASE";
    if let Ok(case) = std::env::var(CASE) {
        let scratch = Scratch::new();
        let result = SecretStore::open(&scratch.0);
        if case == "invalid" {
            assert_eq!(
                result.err().unwrap(),
                "ENTROPY_SECRET_KEY must encode exactly 32 bytes as hex or Base64"
            );
        } else {
            // Known AES-256-GCM result for a zero key, zero nonce, and empty plaintext.
            let encrypted = EncryptedSecret {
                algorithm: "AES-256-GCM".into(),
                nonce: "00".repeat(12),
                ciphertext: "530f8afbc74536b9a963b4f1c4cb738b".into(),
            };
            assert_eq!(result.unwrap().decrypt(&encrypted).unwrap(), "");
        }
        assert!(!scratch.0.join("secret.key").exists());
        return;
    }

    for (case, key) in [
        ("hex", "00".repeat(32)),
        ("padded", format!("{}=", "A".repeat(43))),
        ("unpadded", "A".repeat(43)),
        ("invalid", "!".repeat(64)),
    ] {
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "accepts_hex_and_base64_environment_keys_without_writing_a_file",
            ])
            .env(CASE, case)
            .env("ENTROPY_SECRET_KEY", key)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "Environment key case {case} failed: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}
