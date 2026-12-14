//! M7.07 acceptance: long-output excerpts honour their byte budget on
//! multibyte content without splitting a character, and clipped output
//! always points at the handle that carries the full log.

use harness::command::CommandLog;

#[test]
fn multibyte_excerpt_stays_within_its_byte_budget() {
    let log = CommandLog::open_in_memory().unwrap();
    // 2-byte and 3-byte characters: a char-count clip can emit up to 4x the
    // budget in bytes.
    let output = "héllo ✓ ".repeat(50);
    let handle = log
        .record("card-1", "attempt-1", "echo", 0, "rev-1", &output)
        .unwrap();
    let max_bytes = 16;
    let excerpt = log.excerpt(&handle, max_bytes).unwrap();
    let (content, rest) = excerpt
        .split_once("\n[")
        .expect("excerpt must carry its markers");
    assert!(
        content.len() <= max_bytes,
        "content exceeded the byte budget: {} > {max_bytes}",
        content.len()
    );
    assert!(
        content.is_char_boundary(content.len()),
        "clip must not split a character"
    );
    assert!(
        rest.contains("truncated"),
        "clipped output must say so: {excerpt}"
    );
    assert!(
        excerpt.contains(&format!("[log: {handle}]")),
        "clipped output must point at its handle"
    );
}

#[test]
fn clip_landing_mid_character_shrinks_to_a_boundary() {
    let log = CommandLog::open_in_memory().unwrap();
    let handle = log
        .record("card-1", "attempt-1", "echo", 0, "rev-1", "a✓b")
        .unwrap();
    // max_bytes = 2 lands inside the 3-byte check mark.
    let excerpt = log.excerpt(&handle, 2).unwrap();
    let (content, rest) = excerpt.split_once("\n[").expect("markers");
    assert!(content.len() <= 2, "budget exceeded: {content:?}");
    assert!(content.is_char_boundary(content.len()));
    assert!(rest.contains("truncated"), "{excerpt}");
    assert!(excerpt.contains(&format!("[log: {handle}]")));
}

#[test]
fn unclipped_excerpt_claims_nothing() {
    let log = CommandLog::open_in_memory().unwrap();
    let handle = log
        .record("card-1", "attempt-1", "echo", 0, "rev-1", "ok")
        .unwrap();
    let excerpt = log.excerpt(&handle, 64).unwrap();
    assert!(!excerpt.contains("truncated"), "{excerpt}");
    assert!(excerpt.contains(&format!("[log: {handle}]")));
}
