use entropy_desktop::Config;
use url::Url;

#[test]
fn saves_a_valid_url_and_limits_the_panel_to_its_origin() {
    let config = Config::parse("https://panel.example.test:8443/panel/").unwrap();
    assert_eq!(config.origin(), "https://panel.example.test:8443");
    assert!(config.allows(&Url::parse("https://panel.example.test:8443/api/chat").unwrap()));
    for address in [
        "https://panel.example.test/api/chat",
        "https://panel.example.test:8443.evil.test",
        "http://panel.example.test:8443/",
        "file:///etc/passwd",
        "blob:https://panel.example.test:8443/unsafe",
    ] {
        assert!(!Url::parse(address).is_ok_and(|url| config.allows(&url)));
    }
    let csp = config.csp();
    assert!(csp.contains("default-src 'none'"));
    assert!(csp.contains("connect-src https://panel.example.test:8443"));
    assert!(csp.contains("form-action https://panel.example.test:8443"));
    assert!(!csp
        .split_whitespace()
        .any(|token| matches!(token.trim_end_matches(';'), "http:" | "https:" | "*")));
    let file = std::path::Path::new("/arboretum")
        .join(format!("m100-desktop-config-{}", std::process::id()));
    config.save(&file).unwrap();
    assert_eq!(Config::load(&file).unwrap().url(), config.url());
    std::fs::remove_file(file).unwrap();
}

#[test]
fn refuses_credentials_queries_and_non_web_schemes() {
    for url in [
        "file:///home/user/index.html",
        "javascript:alert(1)",
        "http://user:pass@localhost:8080",
        "https://panel.test/?token=abc",
        "https://panel.test/#login",
        "https://panel.test;script-src/",
    ] {
        assert!(Config::parse(url).is_err(), "{url}");
    }
}

#[cfg(unix)]
#[test]
fn cookie_directories_are_private_and_split_by_origin_port() {
    use std::os::unix::fs::PermissionsExt;
    let root = std::path::Path::new("/arboretum")
        .join(format!("m100-desktop-cookies-{}", std::process::id()));
    let a = Config::parse("https://panel.test:8443/").unwrap();
    let b = Config::parse("https://panel.test:8444/").unwrap();
    let a_dir = a.private_storage(&root).unwrap();
    let b_dir = b.private_storage(&root).unwrap();
    assert_ne!(a_dir, b_dir);
    assert_eq!(
        a_dir,
        Config::parse("https://panel.test:8443/other")
            .unwrap()
            .private_storage(&root)
            .unwrap()
    );
    for dir in [a_dir, b_dir] {
        assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn notification_poll_backs_off_and_recovers() {
    let mut backoff = entropy_desktop::NotificationBackoff::default();
    assert_eq!(backoff.after_result(true).as_secs(), 5);
    for seconds in [10, 20, 40, 60, 60] {
        assert_eq!(backoff.after_result(false).as_secs(), seconds);
    }
    assert_eq!(backoff.after_result(true).as_secs(), 5);
}
