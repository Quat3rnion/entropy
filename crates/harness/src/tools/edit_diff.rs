use super::*;

pub(super) fn closest_line_hint(current: &str, old: &str) -> String {
    let crlf_note = if old.contains("\r\n") && !current.contains("\r\n") {
        " (old_string uses CRLF line endings while the file uses LF)"
    } else if !old.contains("\r\n") && current.contains("\r\n") && old.contains('\n') {
        " (file uses CRLF line endings while old_string uses LF)"
    } else {
        ""
    };
    let anchor = old
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_else(|| old.trim());
    if anchor.is_empty() {
        return format!("Closest line: (none){crlf_note}");
    }
    let anchor_tokens: Vec<&str> = anchor
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|tok| tok.len() >= 2)
        .collect();
    let anchor_ws: Vec<&str> = anchor.split_whitespace().collect();
    let mut best: Option<(usize, bool, usize, &str)> = None;
    for (index, line) in current.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (score, ws_diff) = if trimmed == anchor {
            (1000, true)
        } else if !anchor_ws.is_empty() && trimmed.split_whitespace().eq(anchor_ws.iter().copied())
        {
            (900, true)
        } else if trimmed.contains(anchor) || anchor.contains(trimmed) {
            let shorter = trimmed.len().min(anchor.len());
            let longer = trimmed.len().max(anchor.len()).max(1);
            (500 + (shorter * 300) / longer, false)
        } else if !anchor_tokens.is_empty() {
            let matched = anchor_tokens
                .iter()
                .filter(|tok| trimmed.contains(**tok))
                .count();
            if matched == 0 {
                continue;
            }
            ((matched * 400) / anchor_tokens.len(), false)
        } else {
            continue;
        };
        if best.is_none_or(|(best_score, _, _, _)| score > best_score) {
            best = Some((score, ws_diff, index + 1, line));
        }
    }
    match best {
        Some((_, ws_diff, line_no, line)) => {
            let ws_note = if ws_diff {
                " (indentation or whitespace differs)"
            } else {
                ""
            };
            format!("Closest line (line {line_no}): {line}{ws_note}{crlf_note}")
        }
        None => format!("Closest line: (none){crlf_note}"),
    }
}

pub(super) fn format_edit_diff(before: &str, after: &str) -> String {
    if before == after {
        return "(no textual change)".to_owned();
    }
    let old_lines: Vec<&str> = before.lines().collect();
    let new_lines: Vec<&str> = after.lines().collect();
    if old_lines == new_lines {
        return "(line endings or trailing newline changed)".to_owned();
    }
    let mut prefix = 0usize;
    while prefix < old_lines.len()
        && prefix < new_lines.len()
        && old_lines[prefix] == new_lines[prefix]
    {
        prefix += 1;
    }
    let mut suffix = 0usize;
    while suffix + prefix < old_lines.len()
        && suffix + prefix < new_lines.len()
        && old_lines[old_lines.len() - 1 - suffix] == new_lines[new_lines.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_mid = &old_lines[prefix..old_lines.len() - suffix];
    let new_mid = &new_lines[prefix..new_lines.len() - suffix];

    const MAX_DIFF_LINES: usize = 80;
    let mut out = format!(
        "@@ -{},{} +{},{} @@\n",
        prefix + 1,
        old_mid.len(),
        prefix + 1,
        new_mid.len()
    );
    let mut shown = 0usize;
    let mut omitted = 0usize;

    let mut push_line = |line: String| {
        if shown < MAX_DIFF_LINES {
            out.push_str(&line);
            out.push('\n');
            shown += 1;
        } else {
            omitted += 1;
        }
    };

    if old_mid.len().saturating_mul(new_mid.len()) <= 200_000 {
        // Exact LCS over the changed span so duplicate, blank and moved lines
        // are always reported accurately.
        let m = old_mid.len();
        let n = new_mid.len();
        let mut dp = vec![0u32; (m + 1) * (n + 1)];
        let stride = n + 1;
        for i in (0..m).rev() {
            for j in (0..n).rev() {
                dp[i * stride + j] = if old_mid[i] == new_mid[j] {
                    dp[(i + 1) * stride + (j + 1)] + 1
                } else {
                    dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
                };
            }
        }
        let mut i = 0;
        let mut j = 0;
        while i < m && j < n {
            if old_mid[i] == new_mid[j] {
                push_line(format!("  {}", old_mid[i]));
                i += 1;
                j += 1;
            } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
                push_line(format!("- {}", old_mid[i]));
                i += 1;
            } else {
                push_line(format!("+ {}", new_mid[j]));
                j += 1;
            }
        }
        while i < m {
            push_line(format!("- {}", old_mid[i]));
            i += 1;
        }
        while j < n {
            push_line(format!("+ {}", new_mid[j]));
            j += 1;
        }
        drop(push_line);
    } else {
        for line in old_mid.iter().take(40) {
            push_line(format!("- {line}"));
        }
        for line in new_mid.iter().take(40) {
            push_line(format!("+ {line}"));
        }
        drop(push_line);
        omitted += old_mid.len().saturating_sub(40) + new_mid.len().saturating_sub(40);
    }

    if omitted > 0 {
        out.push_str(&format!("... ({omitted} more diff lines omitted)\n"));
    }
    out
}

pub(super) fn collect_files(
    root: &PathBuf,
    pattern: &crate::glob_pattern::GlobPattern,
    out: &mut Vec<String>,
) {
    for entry in walk(root) {
        let rel = entry
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .to_string();
        if pattern.matches(&rel) {
            out.push(rel);
        }
    }
}
