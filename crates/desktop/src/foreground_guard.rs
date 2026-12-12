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
