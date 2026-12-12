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
    let file = std::env::temp_dir().join(format!("m100-desktop-config-{}", std::process::id()));
    config.save(&file).unwrap();
    assert_eq!(Config::load(&file).unwrap().url(), config.url());
    std::fs::remove_file(file).unwrap();
}

#[test]
fn blob_images_are_allowed_only_in_img_src() {
    let config = Config::parse("https://panel.example.test:8443/").unwrap();
    let origin = config.origin();
    let csp = config.csp();
    let mut directives: Vec<(&str, Vec<&str>)> = csp
        .split(';')
        .map(|directive| {
            let mut parts = directive.split_whitespace();
            (parts.next().unwrap_or(""), parts.collect())
        })
        .collect();
    // The chat composer previews an attached image with a blob: URL that this
    // page created. Only img-src may allow that scheme.
    let img = directives
        .iter()
        .find(|(name, _)| *name == "img-src")
        .expect("the policy has an img-src directive");
    assert_eq!(
        img.1,
        [origin.as_str(), "blob:"],
        "blob: is the only added image source"
    );
    for (name, sources) in &directives {
        if *name != "img-src" {
            assert!(
                !sources.iter().any(|source| source.starts_with("blob:")),
                "{name} must not allow blob:"
            );
        }
    }
    // No other rule changes: the same directives, each with its former sources.
    let mut expected: Vec<(&str, Vec<&str>)> = vec![
        ("default-src", vec!["'none'"]),
        ("script-src", vec![origin.as_str()]),
        ("style-src", vec![origin.as_str(), "'unsafe-inline'"]),
        ("font-src", vec![origin.as_str()]),
        ("connect-src", vec![origin.as_str()]),
        ("media-src", vec![origin.as_str()]),
        ("frame-src", vec![origin.as_str()]),
        ("worker-src", vec!["'none'"]),
        ("form-action", vec![origin.as_str()]),
        ("base-uri", vec!["'none'"]),
        ("object-src", vec!["'none'"]),
        ("img-src", vec![origin.as_str(), "blob:"]),
    ];
    directives.sort_unstable();
    expected.sort_unstable();
    assert_eq!(directives, expected, "only img-src gained a source");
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

#[cfg(windows)]
#[test]
fn profile_directories_are_split_by_origin_port() {
    let root = std::env::temp_dir().join(format!("m100-desktop-profiles-{}", std::process::id()));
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
    assert!(a_dir.is_dir());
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
