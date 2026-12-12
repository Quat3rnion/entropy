use entropy_push_relay::{unifiedpush::UnifiedPush, Delivery};

#[test]
fn only_explicit_https_origins_can_receive_challenges() {
    let push = UnifiedPush::new("https://push.example:8443").unwrap();
    assert!(push.accepts("https://push.example:8443/push/a?key=b"));
    for endpoint in [
        "http://push.example:8443/push",
        "https://push.example/push",
        "https://push.example.other:8443/push",
        "https://user@push.example:8443/push",
        "https:////user@push.example:8443/push",
        "https://push.example:8443/push#fragment",
    ] {
        assert!(!push.accepts(endpoint));
    }
    for origin in [
        "https://127.0.0.1",
        "https://[::ffff:127.0.0.1]",
        "https://[fd00::1]",
        "https://169.254.169.254",
        "https://push.example/push",
        "https://*.example",
        "https://push.example?secret",
    ] {
        assert!(UnifiedPush::new(origin).is_err());
    }
}
