//! Classifies whether a card explicitly asks for code edits. Only explicit
//! implementation labels and imperative change-verb lines count; questions,
//! research, analysis, operational, and read-only cards never do.

/// Labels that explicitly ask for code changes. Matched exactly, case aside.
const IMPLEMENTATION_LABELS: &[&str] = &[
    "implementation",
    "code-change",
    "bug",
    "bugfix",
    "feature",
    "refactor",
];

/// Labels that say the card is not a code change. Matched exactly.
const NO_EDIT_LABELS: &[&str] = &["research", "analysis", "question", "ops", "read-only"];

/// Base form only; generic verbs like "add" or "update" are left out on purpose.
const CHANGE_VERBS: &[&str] = &["implement", "fix", "refactor", "rewrite", "rename"];

pub(super) fn requires_edits(title: &str, body: &str, labels: &[String]) -> bool {
    let mut explicit = false;
    let mut blocked = false;
    for label in labels {
        let label = label.trim().to_ascii_lowercase();
        explicit |= IMPLEMENTATION_LABELS.contains(&label.as_str());
        blocked |= NO_EDIT_LABELS.contains(&label.as_str());
    }
    // An issue title or label can name the eventual fix even when the
    // current request is only to investigate it.
    if blocked
        || title.lines().chain(body.lines()).map(clean).any(|line| {
            [
                "research",
                "analysis",
                "analyze",
                "investigate",
                "read-only",
                "read only",
                "do not edit",
                "do not modify",
                "no edits",
                "no code changes",
                "don't edit",
            ]
            .iter()
            .any(|prefix| starts_at_word(&line, prefix))
        })
    {
        return false;
    }
    explicit || text_requests_edits(title) || text_requests_edits(body)
}

/// Counts a card when any line opens with a change verb, past decoration and
/// one optional "please"; line-initial matching keeps hedges and questions out.
fn text_requests_edits(text: &str) -> bool {
    text.lines().map(clean).any(|line| {
        !line.ends_with('?')
            && (CHANGE_VERBS.iter().any(|verb| starts_at_word(&line, verb))
                || [
                    "add", "update", "change", "remove", "edit", "expose", "replace",
                ]
                .iter()
                .any(|verb| starts_at_word(&line, verb))
                    && line.split_whitespace().any(|word| {
                        matches!(
                            word.trim_matches(|c: char| !c.is_alphanumeric()),
                            "function"
                                | "method"
                                | "endpoint"
                                | "api"
                                | "tests"
                                | "test"
                                | "parser"
                                | "schema"
                                | "component"
                        ) || word.starts_with("src/")
                            || word.starts_with("/v1/")
                    }))
    })
}

/// Lowercases and strips headings, quotes, list markers, checkboxes, polite openers.
fn clean(line: &str) -> String {
    let mut s = line.trim().to_ascii_lowercase();
    while let Some(stripped) = strip_decoration(&s) {
        s = stripped;
    }
    s
}

fn strip_decoration(s: &str) -> Option<String> {
    for prefix in ["#", ">", "-", "*", "+", "[ ]", "[x]", "please"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            if rest.is_empty() || rest.chars().next().is_none_or(char::is_whitespace) {
                return Some(rest.trim_start().to_string());
            }
        }
    }
    None
}

/// True when `text` opens with `word` on a word boundary.
fn starts_at_word(text: &str, word: &str) -> bool {
    if !text.starts_with(word) {
        return false;
    }
    text[word.len()..]
        .chars()
        .next()
        .is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '-'))
}

#[cfg(test)]
mod tests {
    use super::requires_edits;

    fn labels(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_string()).collect()
    }

    #[test]
    fn labels_drive_the_answer() {
        let analysis = labels(&["analysis"]);
        assert!(!requires_edits(
            "Fix login",
            "",
            &labels(&["bug", "analysis"])
        ));
        assert!(requires_edits("Add tests for login", "", &[]));
        assert!(!requires_edits("Add a user", "", &[]));
        assert!(requires_edits("", "", &labels(&["bug"])));
        assert!(requires_edits("", "", &labels(&["Implementation"])));
        assert!(!requires_edits("", "Rewrite the parser", &analysis));
        assert!(!requires_edits("Fix the login", "", &labels(&["research"])));
    }

    #[test]
    fn imperative_requests_count() {
        let checklist = "- [ ] Refactor the parser\nIt is hard to read.";
        assert!(requires_edits("Fix the login crash", "", &[]));
        assert!(requires_edits("", "Please fix the broken import.", &[]));
        assert!(requires_edits("", checklist, &[]));
    }

    #[test]
    fn everything_else_is_ambiguous() {
        for case in [
            "Research caching strategies.",
            "Analyze the flaky test.",
            "Should we add retries?",
            "Consider adding a cache.",
            "Do not edit any files.",
            "This card is read-only.",
            "Fixed and unfixed states confuse readers.",
        ] {
            assert!(!requires_edits(case, "", &[]), "{case}");
        }
    }
}
