use harness::compaction::{
    compact, default_order, estimate_tokens, fallback, shake, CompactMessage, Method, ShakeTarget,
};

fn message(id: &str, role: &str, text: &str) -> CompactMessage {
    CompactMessage {
        id: id.into(),
        role: role.into(),
        text: text.into(),
        images: 0,
        thinking: None,
        protected: false,
    }
}

#[test]
fn elide_keeps_tool_pairs_and_protected_messages_in_place() {
    let text = "abc ".repeat(241);
    let edge = "abc ".repeat(240);
    assert_eq!(estimate_tokens(&text), 241);
    assert_eq!(estimate_tokens(&edge), 240);
    let mut protected = message("protected", "system", &text);
    protected.protected = true;
    let messages = [
        protected,
        message("call", "tool_call", "Run the tests."),
        message("result/1", "tool_result", &text),
        message("result%2f1", "tool_result", &text),
        message("edge", "user", &edge),
    ];
    let original = messages.clone();
    let result = shake(&messages, ShakeTarget::Elide);
    assert_eq!(result.method, Method::Shake);
    assert_eq!(result.summary, None);
    assert_eq!(result.artifacts.len(), 2);
    assert_ne!(result.artifacts[0], result.artifacts[1]);
    for (index, (kept, before)) in result.kept.iter().zip(&messages).enumerate() {
        assert_eq!(kept.id, before.id);
        assert_eq!(kept.role, before.role);
        if (2..=3).contains(&index) {
            let reference = &result.artifacts[index - 2];
            assert!(reference.starts_with("artifact://"));
            assert!(kept.text.contains(reference));
            assert_ne!(kept.text, before.text);
        } else {
            assert_eq!(kept, before);
        }
    }
    assert_eq!(result.kept.len(), messages.len());
    assert!(result.after_tokens < result.before_tokens);
    assert_eq!(result, shake(&messages, ShakeTarget::Elide));
    assert_eq!(messages, original);
}

#[test]
fn token_estimates_account_for_characters_and_words() {
    assert_eq!(estimate_tokens(" \t\n"), 0);
    assert_eq!(estimate_tokens("abcde"), 2);
    assert_eq!(estimate_tokens("a b c d"), 4);
    assert_eq!(estimate_tokens("abcd\u{e9}"), 2);
}

#[test]
fn compaction_never_grows_context_or_replays_a_full_bulk_result() {
    let bulk = "[x,a:b;{}]".repeat(100_000);
    assert!(estimate_tokens(&bulk) >= bulk.len() * 3 / 4);
    let messages = [
        message("goal", "user", "Find matching sources."),
        message("large", "tool_result", &bulk),
    ];
    for method in [Method::Soft, Method::Handoff] {
        let result = compact(&messages, method, Some(&"focus".repeat(300_000)));
        assert!(result.after_tokens < result.before_tokens);
        assert!(result.kept.iter().all(|entry| entry.text.len() <= 16_384));
        assert!(result.summary.as_deref().unwrap_or_default().len() <= 16_384);
        if method == Method::Soft {
            assert!(result.kept[1].text.contains("[tool result truncated"));
        }
    }

    let tiny = [message("tiny", "user", "Hi")];
    for method in [Method::Soft, Method::Handoff] {
        let result = compact(&tiny, method, None);
        assert!(result.after_tokens <= result.before_tokens);
    }
    let long_id = message(&"%".repeat(1000), "tool_result", &"x".repeat(1000));
    let result = shake(&[long_id], ShakeTarget::Elide);
    assert!(result.after_tokens <= result.before_tokens);
}

#[test]
fn dispatch_order_and_fallback_routes_are_distinct() {
    use Method::{Handoff, Remote, Shake, Snapcompact, Soft};
    assert_eq!(
        default_order(),
        vec![Remote, Snapcompact, Handoff, Shake, Soft]
    );
    assert_eq!(fallback(Remote), Soft);
    assert_eq!(fallback(Snapcompact), Handoff);
    assert_eq!(fallback(Handoff), Shake);
    assert_eq!(fallback(Shake), Soft);
    assert_eq!(fallback(Soft), Soft);

    let messages = [message("large", "user", &"x".repeat(1_000))];
    assert_eq!(
        compact(&messages, Shake, None),
        shake(&messages, ShakeTarget::Elide)
    );
}

#[test]
fn remote_and_snapcompact_keep_context_until_external_work_is_available() {
    let messages = [message("first", "user", "Inspect the build.")];
    let remote = compact(&messages, Method::Remote, Some("build"));
    assert_eq!(remote.method, Method::Remote);
    assert_eq!(remote.kept, messages);
    assert!(remote.note.contains("provider-native replay"));
    assert_eq!(remote.after_tokens, remote.before_tokens);
    assert!(remote.summary.is_none());
    assert!(remote.artifacts.is_empty());

    let snap = compact(&messages, Method::Snapcompact, None);
    assert_eq!(snap.method, Method::Snapcompact);
    assert_eq!(snap.kept, messages);
    assert_eq!(snap.after_tokens, snap.before_tokens);
    assert!(snap.summary.is_none());
    assert_eq!(snap.artifacts.len(), 1);
    assert!(snap.artifacts[0].starts_with("artifact://"));
    assert!(snap.artifacts[0].contains("image-archive"));
    assert!(snap.note.contains("vision model"));
    assert_eq!(snap, compact(&messages, Method::Snapcompact, None));
}

#[test]
fn soft_keeps_the_last_four_unprotected_messages_and_all_protected_messages() {
    let mut messages = [
        message("old", "user", "The first request."),
        message("rule", "system", "Follow this rule."),
        message("middle", "tool_result", &"a".repeat(1_000)),
        message("fourth_from_last", "assistant", "First retained message."),
        message("third_from_last", "user", "Second retained message."),
        message("second_from_last", "assistant", "Third retained message."),
        message("recent_rule", "system", "Follow this other rule."),
        message("new", "user", "The final request."),
    ];
    messages[1].protected = true;
    messages[2].images = 2;
    messages[2].thinking = Some("Old analysis.".into());
    messages[6].protected = true;
    let original = messages.clone();
    let result = compact(&messages, Method::Soft, Some("deployment"));
    assert_eq!(result.method, Method::Soft);
    assert_eq!(
        result
            .kept
            .iter()
            .map(|message| message.id.as_str())
            .collect::<Vec<_>>(),
        [
            "rule",
            "fourth_from_last",
            "third_from_last",
            "second_from_last",
            "recent_rule",
            "new"
        ],
    );
    assert_eq!(result.kept[0], messages[1]);
    assert_eq!(result.kept[4], messages[6]);
    assert_eq!((result.removed_images, result.removed_thinking), (2, 1));
    let summary = result.summary.as_deref().unwrap();
    for text in ["deployment", "The first request.", "The final request."] {
        assert!(summary.contains(text));
    }
    let tail_tokens: usize = result
        .kept
        .iter()
        .map(|message| estimate_tokens(&message.text))
        .sum();
    assert_eq!(result.after_tokens, tail_tokens + estimate_tokens(summary));
    assert!(result.after_tokens < result.before_tokens);
    assert_eq!(result, compact(&messages, Method::Soft, Some("deployment")));
    assert_eq!(messages, original);
}

#[test]
fn handoff_separates_explicit_goals_decisions_progress_and_next_steps() {
    let mut rule = message("rule", "system", "Keep the logs.");
    rule.protected = true;
    let messages = [
        rule,
        message("first", "user", "Goal: Ship the release."),
        message(
            "second",
            "assistant",
            "Decision: Use the existing build.\nProgress: Unit checks passed.\nNext step: Run smoke tests.",
        ),
        message(
            "log",
            "tool_result",
            &("Progress: Unit checks passed. ".repeat(100)),
        ),
    ];
    let result = compact(&messages, Method::Handoff, Some("release"));
    assert_eq!(result.method, Method::Handoff);
    assert!(result.kept.contains(&messages[0]));
    assert!(result.artifacts.is_empty());
    let summary = result.summary.unwrap();
    assert!(summary.contains("Focus: release"));
    assert!(summary.contains("Goals:\n- Ship the release."));
    assert!(summary.contains("Decisions:\n- Use the existing build."));
    assert!(summary.contains("Progress:\n- Unit checks passed."));
    assert!(summary.contains("Next steps:\n- Run smoke tests."));
}

#[test]
fn image_and_thinking_shakes_remove_only_the_requested_unprotected_blocks() {
    let mut rule = message("rule", "system", "Retain this message.");
    rule.protected = true;
    rule.images = 1;
    rule.thinking = Some("Keep this block.".into());
    let mut request = message("first", "user", "Inspect the build.");
    request.images = 3;
    request.thinking = Some("abcd".into());
    let mut response = message("second", "assistant", "Review the result.");
    response.images = 2;
    response.thinking = Some("abcdefgh".into());
    let messages = [rule, request, response];
    let original = messages.clone();
    let images = shake(&messages, ShakeTarget::Images);
    assert_eq!((images.removed_images, images.removed_thinking), (5, 0));
    assert_eq!(images.kept[0], messages[0]);
    assert_eq!(images.kept[1].images, 0);
    assert_eq!(images.kept[2].images, 0);
    assert_eq!(images.kept[1].thinking, messages[1].thinking);
    assert!(images.artifacts.is_empty());
    assert!(images.after_tokens < images.before_tokens);

    let thinking = shake(&messages, ShakeTarget::Thinking);
    assert_eq!((thinking.removed_images, thinking.removed_thinking), (0, 2));
    assert_eq!(thinking.kept[0], messages[0]);
    assert_eq!(thinking.kept[1].images, messages[1].images);
    assert_eq!(thinking.kept[1].thinking, None);
    assert_eq!(thinking.kept[2].thinking, None);
    assert!(thinking.artifacts.is_empty());
    assert_eq!(thinking.before_tokens - thinking.after_tokens, 3);
    assert_eq!(messages, original);
}
