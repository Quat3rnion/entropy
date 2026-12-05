use entropy_client::PublishedRelease;
use std::cmp::Ordering::{Equal, Greater, Less};

fn release(version: &str) -> PublishedRelease {
    PublishedRelease {
        version: version.into(),
        tag: format!("v{version}"),
        prerelease: version.contains('-'),
        url: format!("https://github.com/Quat3rnion/entropy/releases/tag/v{version}"),
    }
}

#[test]
fn release_comparison_uses_semver_precedence() {
    for (published, installed, expected) in [
        ("0.10.0", "0.2.9", Greater),
        ("1.2.3-rc.2", "1.2.3-rc.10", Less),
        ("1.2.3", "1.2.3-rc.10", Greater),
        ("1.2.3+latest", "1.2.3+local", Equal),
    ] {
        let actual = release(published).compare_to_installed(installed);
        assert_eq!(actual, Some(expected), "{published} vs {installed}");
    }
    assert_eq!(release("latest").compare_to_installed("1.2.3"), None);
}

#[test]
fn only_the_canonical_release_url_is_exposed() {
    let mut published = release("1.2.3-rc.10+build");
    assert_eq!(
        published.canonical_url(),
        Some("https://github.com/Quat3rnion/entropy/releases/tag/v1.2.3-rc.10+build")
    );
    for url in [
        "https://github.com@unexpected.test/Quat3rnion/entropy/releases/tag/v1.2.3-rc.10+build",
        "https://github.com/another/entropy/releases/tag/v1.2.3-rc.10+build",
        "https://github.com/Quat3rnion/entropy/releases/tag/v1.2.3",
    ] {
        published.url = url.into();
        assert_eq!(published.canonical_url(), None, "{url}");
    }
    assert_eq!(release("../latest").canonical_url(), None);
}
