/// The native consent generation and session must still match when the
/// response arrives. The server must echo the expected controller and install.
pub(crate) fn current(
    expected: (u64, &str, &str, &str),
    actual: (u64, &str, &str, &str),
    expires_at: i64,
    now: i64,
) -> bool {
    expected == actual && now < expires_at
}

/// The HTTP status that ends authority: the server rejects the session or
/// the registration no longer exists. Every other status is transient and
/// the poll may back off and retry. Dependency-free so the default (no
/// native features) test build can include this file.
pub(crate) fn authority_status(status: u16) -> bool {
    matches!(status, 401 | 403 | 404)
}

/// True while a transient retry may continue: the session cookie is still
/// present and unchanged, and the registration has not expired locally.
/// False means the install must stop instead of retrying stale credentials
/// through the outage.
pub(crate) fn session_holds(token: Option<&str>, cookie: &str, expires_at: i64, now: i64) -> bool {
    token == Some(cookie) && now < expires_at
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Auth rejection and a vanished registration end the install's
    /// authority: delivery must stop immediately, not retry.
    #[test]
    fn authority_status_covers_auth_rejection_and_vanished_registration() {
        for status in [401, 403, 404] {
            assert!(authority_status(status), "{status} ends authority");
        }
    }

    /// Every other status is transient: the poll may back off and retry,
    /// and the registration survives.
    #[test]
    fn non_authority_statuses_do_not_end_authority() {
        for status in [200, 400, 405, 429, 500, 502, 503] {
            assert!(!authority_status(status), "{status} is retryable");
        }
    }

    /// A transient retry may continue only while the session cookie is
    /// still present and unchanged and the registration has not expired
    /// locally; otherwise the install must stop instead of retrying stale
    /// credentials through the outage.
    #[test]
    fn session_holds_until_cookie_changes_or_registration_expires() {
        assert!(session_holds(Some("cookie-a"), "cookie-a", 50, 49));
        assert!(!session_holds(None, "cookie-a", 50, 49), "cookie gone");
        assert!(
            !session_holds(Some("cookie-b"), "cookie-a", 50, 49),
            "cookie changed"
        );
        assert!(
            !session_holds(Some("cookie-a"), "cookie-a", 50, 50),
            "expired"
        );
    }
}
