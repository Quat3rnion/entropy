use std::process::Command;

#[test]
fn refuses_public_http_before_loading_credentials() {
    let output = Command::new(env!("CARGO_BIN_EXE_entropy-push-relay"))
        .env_clear()
        .env("ENTROPY_RELAY_LISTEN", "0.0.0.0:0")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("loopback"));
}
