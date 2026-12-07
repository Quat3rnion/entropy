use regex_lite::Regex;

pub(crate) const SYNTAX: &str =
    "Use ** across directories, * and ? within a segment, {a,b} for alternatives, and [...] for a character class. Escape a metacharacter with a backslash.";

const MAX_ALTERNATIVES: usize = 256;

/// A compiled checkout-relative glob. Patterns without `/` match basenames
/// anywhere in the checkout, so `*.rs` still finds nested Rust files.
pub(crate) struct GlobPattern(Vec<(Vec<Segment>, bool)>);

enum Segment {
    Recursive,
    Name(Regex),
}

// Both brace expansion and segment compilation must agree which brackets
// belong to a class. A leading unescaped ] is literal, even after !.
fn class(
    chars: &mut std::iter::Peekable<impl Iterator<Item = (usize, char)>>,
    mut literal: impl FnMut(char, bool),
) -> Result<bool, String> {
    let negated = chars.next_if(|&(_, c)| c == '!').is_some();
    let mut first = true;
    while let Some((_, c)) = chars.next() {
        match c {
            ']' if !first => return Ok(negated),
            '\\' => literal(
                chars
                    .next()
                    .ok_or("A glob escape must be followed by a character.")?
                    .1,
                true,
            ),
            _ => literal(c, false),
        }
        first = false;
    }
    Err("An opening [ must have a closing ] in a glob class.".into())
}

fn segments(pattern: &str) -> Result<Vec<Segment>, String> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut escaped = None;
    for (index, c) in pattern.char_indices() {
        match (escaped.take(), c) {
            (escape, '/') => {
                parts.push(segment(&pattern[start..escape.unwrap_or(index)])?);
                start = index + 1;
            }
            (None, '\\') => escaped = Some(index),
            _ => {}
        }
    }
    parts.push(segment(&pattern[start..])?);
    Ok(parts)
}

fn segment(pattern: &str) -> Result<Segment, String> {
    if pattern == "**" {
        return Ok(Segment::Recursive);
    }
    let mut regex = String::from(r"\A");
    let mut chars = pattern.char_indices().peekable();
    while let Some((_, c)) = chars.next() {
        match c {
            '\\' => {
                let (_, lit) = chars
                    .next()
                    .ok_or("A glob escape must be followed by a character.")?;
                regex.push_str(&format!(r"\x{{{:x}}}", lit as u32));
            }
            '*' if matches!(chars.peek(), Some((_, '*'))) => {
                return Err("** must be a complete path segment.".into())
            }
            '*' => regex.push_str("(?s:.*)"),
            '?' => regex.push_str("(?s:.)"),
            '[' => {
                regex.push('[');
                let start = regex.len();
                let negated = class(&mut chars, |lit, escaped| {
                    if lit == '-' && !escaped {
                        regex.push('-');
                    } else {
                        regex.push_str(&format!(r"\x{{{:x}}}", lit as u32));
                    }
                })?;
                if negated {
                    regex.insert(start, '^');
                }
                regex.push(']');
            }
            _ => regex.push_str(&format!(r"\x{{{:x}}}", c as u32)),
        }
    }
    regex.push_str(r"\z");
    Regex::new(&regex)
        .map(Segment::Name)
        .map_err(|e| e.to_string())
}

fn match_path(pattern: &[Segment], path: &[&str]) -> bool {
    let (mut pat, mut file) = (0, 0);
    let mut retry = None;
    while file < path.len() {
        match pattern.get(pat) {
            Some(Segment::Recursive) => {
                pat += 1;
                retry = Some((pat, file));
            }
            Some(Segment::Name(name)) if name.is_match(path[file]) => {
                pat += 1;
                file += 1;
            }
            _ => match retry.as_mut() {
                Some((next, tried)) => {
                    *tried += 1;
                    (pat, file) = (*next, *tried);
                }
                None => return false,
            },
        }
    }
    // A final ** requires at least one path segment below its directory.
    // Interior ** still matches zero or more directories.
    pat == pattern.len()
}

impl GlobPattern {
    pub(crate) fn new(pattern: &str) -> Result<Self, String> {
        if pattern.len() > 4096 {
            return Err("The glob pattern is longer than 4096 bytes.".into());
        }
        let mut pending = vec![pattern.to_owned()];
        let mut compiled = Vec::new();
        while let Some(pattern) = pending.pop() {
            let mut braces = Vec::new();
            let mut expansion = None;
            let mut chars = pattern.char_indices().peekable();
            while let Some((i, c)) = chars.next() {
                match c {
                    '\\' => {
                        chars.next();
                    }
                    '[' => {
                        class(&mut chars, |_, _| {})?;
                    }
                    '{' => braces.push(vec![i]),
                    ',' => {
                        if let Some(group) = braces.last_mut() {
                            group.push(i);
                        }
                    }
                    '}' if !braces.is_empty() => {
                        let mut group = braces.pop().unwrap();
                        if group.len() > 1 {
                            group.push(i);
                            expansion = Some(group);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if let Some(group) = expansion {
                if pending.len() + compiled.len() + group.len() - 1 > MAX_ALTERNATIVES {
                    return Err("The glob expands to more than 256 alternatives.".into());
                }
                for pair in group.windows(2) {
                    pending.push(format!(
                        "{}{}{}",
                        &pattern[..group[0]],
                        &pattern[pair[0] + 1..pair[1]],
                        &pattern[group[group.len() - 1] + 1..],
                    ));
                }
                continue;
            }
            let basename = !pattern.contains('/');
            let pattern = pattern.strip_prefix("./").unwrap_or(&pattern);
            let parts = segments(pattern)?;
            compiled.push((parts, basename));
        }
        Ok(Self(compiled))
    }

    pub(crate) fn matches(&self, rel_path: &str) -> bool {
        let path: Vec<_> = rel_path.split('/').collect();
        !rel_path.is_empty()
            && self.0.iter().any(|(pattern, basename)| {
                match_path(
                    pattern,
                    if *basename {
                        &path[path.len() - 1..]
                    } else {
                        &path
                    },
                )
            })
    }
}

// Use the compiled form instead when filtering multiple paths.
#[allow(dead_code)] // Shared with the grep file filter at integration.
pub(crate) fn matches(pattern: &str, rel_path: &str) -> bool {
    GlobPattern::new(pattern).is_ok_and(|glob| glob.matches(rel_path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_globstar_and_literal_escapes() {
        assert!(matches("**", "file"));
        assert!(matches("**", "a/b/file"));
        assert!(matches("src/**", "src/lib.rs"));
        assert!(matches("src/**", "src/deep/lib.rs"));
        assert!(!matches("src/**", "src"));
        assert!(matches(r"src/\{a,b\}/\[a\]\?\*.rs", "src/{a,b}/[a]?*.rs"));
        assert!(matches(r"{src/a\,b,src/c}.rs", "src/a,b.rs"));
        assert!(matches(r"src/[a\]z].rs", "src/].rs"));
        assert!(matches(r"src\/file", "src/file"));
        assert!(!matches(r"src/\*.rs", "src/lib.rs"));
    }

    #[test]
    fn recursive_and_segment_wildcards() {
        for path in ["web/src/Chat.svelte", "web/src/deep/nested/Chat.svelte"] {
            assert!(matches("web/src/**/*.svelte", path));
            assert!(matches("web/src/**/*hat*", path));
        }
        assert!(matches("*.rs", "src/nested/lib.rs"));
        assert!(matches("src/*.rs", "src/lib.rs"));
        assert!(!matches("src/*.rs", "src/nested/lib.rs"));
        assert!(!matches("src/*.rs", "nested/src/lib.rs"));
        assert!(!matches("web/?/x.rs", "web/a/b/x.rs"));
    }

    #[test]
    fn alternatives_and_character_classes() {
        assert!(matches(
            "{src,{test,examples}}/**/[a-z]?*.{ts,js}",
            "examples/main.ts"
        ));
        assert!(matches("[{]a[}].rs", "src/{a}.rs"));
        assert!(!matches("[!a]*.rs", "src/app.rs"));
        assert!(GlobPattern::new(&"{a,b}".repeat(9)).is_err());
    }

    #[test]
    fn braces_in_negated_class_are_not_alternatives() {
        let glob = GlobPattern::new("[!]{a,b}].rs").unwrap();
        assert!(glob.matches("c.rs"));
        for name in [
            "].rs", "{.rs", "a.rs", ",.rs", "b.rs", "}.rs", "a].rs", "b].rs",
        ] {
            assert!(!glob.matches(name), "{name}");
        }
    }
}
