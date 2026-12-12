// Guard the shell's notification boundary even on hosts without WebKitGTK.
#[test]
fn linux_shell_has_no_global_inbox_fallback() {
    let shell = concat!(
        include_str!("../src/main.rs"),
        include_str!("../src/foreground.rs")
    );
    for global_reader in [
        "client.notifications()",
        "\"/api/notifications\"",
        ".push(\"api\").push(\"notifications\")",
    ] {
        assert!(
            !shell.contains(global_reader),
            "unscoped reader: {global_reader}"
        );
    }
}

#[test]
fn stale_inbox_is_rejected_at_display_even_after_a_successful_fetch() {
    #[path = "../src/foreground_guard.rs"]
    mod guard;
    let accept = |epoch, session: &str, controller: &str, id: &str, now| {
        guard::current(
            (4, "cookie-a", "controller-a", "install-a"),
            (epoch, session, controller, id),
            50,
            now,
        )
    };
    assert!(accept(4, "cookie-a", "controller-a", "install-a", 49));
    assert!(!accept(5, "cookie-a", "controller-a", "install-a", 49));
    assert!(!accept(4, "cookie-b", "controller-a", "install-a", 49));
    assert!(!accept(4, "cookie-a", "controller-b", "install-a", 49));
    assert!(!accept(4, "cookie-a", "controller-a", "install-b", 49));
    assert!(!accept(4, "cookie-a", "controller-a", "install-a", 50));
}
