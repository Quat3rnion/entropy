use regex_lite::Regex;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::LazyLock;

const MASK: &str = "[redacted]";

#[derive(Default)]
pub(super) struct Redactor {
    continuation: Option<Continuation>,
    typed: bool,
    dotenv: bool,
    yaml: bool,
}

enum Continuation {
    Indented(usize),
    Plain(usize),
    Quoted { quote: u8, triple: bool },
}

impl Redactor {
    pub(super) fn for_path(path: &str) -> Self {
        let typed = path.rsplit_once('.').is_some_and(|(_, ext)| {
            matches!(
                ext,
                "ts" | "tsx" | "mts" | "cts" | "rs" | "go" | "py" | "kt" | "swift"
            )
        });
        Self {
            typed,
            yaml: path.rsplit_once('.').is_some_and(|(_, ext)| {
                ext.eq_ignore_ascii_case("yml") || ext.eq_ignore_ascii_case("yaml")
            }),
            dotenv: path.rsplit('/').next().is_some_and(|name| {
                name == ".env" || name.starts_with(".env.") || name.ends_with(".env")
            }),
            ..Self::default()
        }
    }
    /// Inspect every input line, including non-matching lines, to track
    /// multiline configuration values. Never buffer a previous line.
    pub(super) fn line<'a>(&mut self, raw: &'a str, mut point: usize) -> (Cow<'a, str>, usize) {
        let indent = raw.len() - raw.trim_start().len();
        let protected = match self.continuation {
            Some(Continuation::Indented(base)) if raw.trim().is_empty() || indent > base => {
                return (Cow::Borrowed(MASK), 0);
            }
            Some(Continuation::Plain(base)) if raw.trim().is_empty() || indent > base => {
                let end = plain_value_end(&raw[indent..]);
                if end == 0 {
                    return (Cow::Borrowed(raw), point);
                }
                return mask(raw, point, std::iter::once(indent..indent + end));
            }
            Some(Continuation::Quoted { quote, triple }) => {
                let Some(end) = quote_end(raw, quote, triple) else {
                    return (Cow::Borrowed(MASK), 0);
                };
                end
            }
            _ => 0,
        };
        self.continuation = None;
        let (mut text, mapped) = mask(raw, point, self.assignments(raw, protected, indent));
        point = mapped;
        // Preserve URL usernames/hosts, plus the surrounding punctuation.
        static TOKENS: LazyLock<[(Regex, usize); 3]> = LazyLock::new(|| {
            [
                (r#"(?i)\b[a-z][a-z0-9+.-]*://[^:/@?#\s"'<>]*:([^/@?#\s"'<>]+)@"#, 1),
                (r#"\b(?:sk-|ghp_|gho_|github_pat_|glpat-|xox[bap]-|hf_)[\w.-]{8,}|\beyJ[\w-]{8,}\.[\w-]{4,}\.[\w-]{4,}"#, 0),
                (r#"(?i)\bbearer\s+([\w.~+/-]{8,}=*)"#, 1),
            ]
            .map(|(pattern, group)| (Regex::new(pattern).expect("grep credential pattern"), group))
        });
        for (regex, group) in TOKENS.iter() {
            let ranges = regex
                .captures_iter(&text)
                .map(|hit| hit.get(*group).unwrap().range());
            if let (Cow::Owned(replacement), mapped) = mask(&text, point, ranges) {
                text = Cow::Owned(replacement);
                point = mapped;
            }
        }
        (text, point)
    }

    fn assignments<'a>(
        &'a mut self,
        raw: &'a str,
        protected: usize,
        indent: usize,
    ) -> impl Iterator<Item = Range<usize>> + 'a {
        static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r#"\b([A-Za-z_][A-Za-z0-9_-]*(?: [Kk][Ee][Yy])?)(["']?)\s*([:=])\s*"#)
                .expect("grep assignment pattern")
        });
        let mut until = protected;
        let mut matches = ASSIGNMENT.captures_iter(&raw[protected..]);
        let mut cookies = None;
        let next = std::iter::from_fn(move || {
            if let Some(value) = cookies.as_mut().and_then(Iterator::next) {
                return Some(value);
            }
            for hit in matches.by_ref() {
                let start = protected + hit.get(0).unwrap().start();
                let mut value_start = protected + hit.get(0).unwrap().end();
                if start < until {
                    continue;
                }
                let key = hit.get(1).unwrap().as_str();
                let quoted_key = !hit.get(2).unwrap().as_str().is_empty();
                let colon = hit.get(3).unwrap().as_str() == ":";
                let value = &raw[value_start..];
                let prefix = &raw[..start];
                let export = !colon && !quoted_key && prefix.trim() == "export";
                let dotenv_assignment =
                    self.dotenv && !colon && !quoted_key && (prefix.trim().is_empty() || export);
                let env_assignment = !colon
                    && (dotenv_assignment
                        || export
                        || key
                            .bytes()
                            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'));
                if !credential_key(key, colon)
                    || value.is_empty()
                    || value.starts_with('=') && !(dotenv_assignment || export)
                    || colon && value.starts_with(':')
                    || colon && !quoted_key && code_annotation(&raw[..start], value, self.typed)
                {
                    continue;
                }
                if colon {
                    let value = yaml_value(value);
                    value_start = raw.len() - value.len();
                    if let Some(block) = yaml_block(value) {
                        self.continuation =
                            Some(Continuation::Indented(yaml_key_indent(prefix, indent)));
                        until = value_start + block.len();
                        continue;
                    }
                }
                let value = &raw[value_start..];
                if colon
                    && !quoted_key
                    && (key.eq_ignore_ascii_case("cookie")
                        || key.eq_ignore_ascii_case("set-cookie"))
                {
                    if let Some(end) = http_header_end(&raw[..start], value) {
                        until = value_start + end;
                        cookies = Some(cookie_values(&raw[..until], value_start));
                        if let Some(value) = cookies.as_mut().and_then(Iterator::next) {
                            return Some(value);
                        }
                        continue;
                    }
                }
                if colon
                    && !quoted_key
                    && (key.eq_ignore_ascii_case("authorization")
                        || key.eq_ignore_ascii_case("proxy-authorization"))
                {
                    let end = http_header_end(prefix, value).unwrap_or(value.len());
                    let header = &value[..end];
                    if let Some((scheme, tail)) = header.split_once(char::is_whitespace) {
                        // RFC HTTP auth schemes are tokens. Mask the entire
                        // credential, including any parameters after a comma.
                        if scheme
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                        {
                            until = value_start + header.trim_end().len();
                            value_start += header.len() - tail.trim_start().len();
                            return (value_start < until).then_some(value_start..until);
                        }
                    }
                }
                let value = &raw[value_start..];
                let end = if let Some(&quote @ (b'"' | b'\'')) = value.as_bytes().first() {
                    let triple = value.as_bytes().starts_with(&[quote; 3]);
                    let open = if triple { 3 } else { 1 };
                    match quote_end(&value[open..], quote, triple) {
                        Some(end) => open + end,
                        None => {
                            self.continuation = Some(Continuation::Quoted { quote, triple });
                            value.len()
                        }
                    }
                } else if self.yaml && colon {
                    let end = plain_value_end(value);
                    if end > 0 && !value.starts_with(['[', '{']) {
                        self.continuation =
                            Some(Continuation::Plain(yaml_key_indent(prefix, indent)));
                    }
                    end
                } else if dotenv_assignment {
                    plain_value_end(value)
                } else {
                    value
                        .char_indices()
                        .find_map(|(i, c)| {
                            (c.is_whitespace()
                                || !env_assignment
                                    && i != 0
                                    && [',', ';', '&', ')', '}', '\'', '"'].contains(&c))
                            .then_some(i)
                        })
                        .unwrap_or(value.len())
                };
                until = value_start + end;
                if end > 0 {
                    return Some(value_start..until);
                }
            }
            None
        });
        (protected > 0)
            .then_some(0..protected)
            .into_iter()
            .chain(next)
    }
}

fn credential_key(key: &str, colon: bool) -> bool {
    let lower = key.to_ascii_lowercase();
    let sensitive = [
        "api_key",
        "api-key",
        "api key",
        "apikey",
        "access_key",
        "access-key",
        "accesskey",
        "private_key",
        "private-key",
        "secret_key",
        "secret-key",
        "token",
        "secret",
        "password",
        "passwd",
        "passphrase",
        "authorization",
        "credential",
        "cookie",
    ];
    let singular = lower.strip_suffix('s').unwrap_or(&lower);
    sensitive.iter().any(|name| {
        singular == *name
            || singular
                .strip_suffix(name)
                .is_some_and(|prefix| prefix.ends_with(['_', '-']))
    }) || (!colon
        && key.ends_with("_KEY")
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))
}

fn value_word(value: &str) -> Option<&str> {
    value.split_ascii_whitespace().next()
}

fn yaml_value(mut value: &str) -> &str {
    while let Some(decorator) = value_word(value).filter(|word| {
        word.len() > 1
            && word.starts_with(['&', '!'])
            && value[word.len()..].starts_with(char::is_whitespace)
    }) {
        value = value[decorator.len()..].trim_start();
    }
    value
}

fn yaml_block(value: &str) -> Option<&str> {
    value_word(value).filter(|word| {
        word.starts_with(['|', '>'])
            && word[1..]
                .bytes()
                .all(|b| matches!(b, b'1'..=b'9' | b'-' | b'+'))
    })
}

fn yaml_key_indent(prefix: &str, indent: usize) -> usize {
    let prefix = prefix.trim_end_matches(['\'', '"']);
    if prefix.trim() == "-" {
        prefix.len()
    } else {
        indent
    }
}

fn plain_value_end(value: &str) -> usize {
    if value.starts_with('#') {
        return 0;
    }
    let end = value
        .match_indices('#')
        .find_map(|(at, _)| value[..at].ends_with(char::is_whitespace).then_some(at))
        .unwrap_or(value.len());
    value[..end].trim_end().len()
}

fn code_annotation(prefix: &str, value: &str, typed: bool) -> bool {
    let prefix = prefix.trim_start();
    let leader = prefix
        .rsplit([';', '{', '}'])
        .next()
        .unwrap_or(prefix)
        .trim_start();
    leader.starts_with("pub ")
        || leader.starts_with("pub(")
        || leader.starts_with("let ")
        || leader.starts_with("mut ")
        || typed
            && (value.starts_with(['&', '<'])
                && value.as_bytes().get(1).is_some_and(|b| *b != b' ')
                && !value.contains(char::is_whitespace)
                || type_value(value))
}

fn type_value(value: &str) -> bool {
    static TYPE_VALUE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^([A-Za-z_$][A-Za-z0-9_.$]*(?:\[\])*)(?:\s*)([;,)]|$)")
            .expect("source type pattern")
    });
    if TYPE_VALUE.is_match(value) {
        return true;
    }
    let Some((name, args)) = value.split_once('<') else {
        return false;
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.$:".contains(&b))
    {
        return false;
    }
    let mut depth = 1;
    for (i, byte) in args.bytes().enumerate() {
        match byte {
            b'<' => depth += 1,
            b'>' => {
                depth -= 1;
                if depth == 0 {
                    let rest = args[i + 1..].trim_start();
                    return rest.is_empty() || rest.starts_with([';', ',', ')']);
                }
            }
            b if b.is_ascii_alphanumeric() || b"_.$:, []&' \t".contains(&b) => {}
            _ => return false,
        }
    }
    false
}

/// Recognize bare HTTP headers, curl's direction marker, and quoted header
/// arguments. Stop before the closing quote so options after it stay intact.
fn http_header_end(prefix: &str, value: &str) -> Option<usize> {
    let prefix = prefix.trim_start();
    if matches!(prefix.trim_end(), "" | ">" | "<") {
        return Some(value.len());
    }
    let quote = *prefix.as_bytes().last()?;
    if !matches!(quote, b'"' | b'\'') {
        return None;
    }
    let before_quote = &prefix[..prefix.len() - 1];
    if !before_quote.is_empty()
        && !before_quote
            .ends_with(|c: char| c.is_whitespace() || matches!(c, '=' | '>' | '<' | '(' | '['))
    {
        return None;
    }
    Some(quote_end(value, quote, false).map_or(value.len(), |end| end - 1))
}

/// Walk each cookie or attribute, retaining its name and masking its value.
fn cookie_values(raw: &str, mut start: usize) -> impl Iterator<Item = Range<usize>> + '_ {
    std::iter::from_fn(move || {
        while let Some(split) = raw[start..].find(['=', ';']) {
            let split = start + split;
            if raw.as_bytes()[split] == b';' {
                start = split + 1;
                continue;
            }
            let value = raw[split + 1..].trim_start();
            let value_start = raw.len() - value.len();
            let after_quote = value.strip_prefix('"').map_or(0, |quoted| {
                quote_end(quoted, b'"', false).map_or(value.len(), |end| end + 1)
            });
            let end = value_start
                + after_quote
                + value[after_quote..]
                    .find(';')
                    .unwrap_or(value.len() - after_quote);
            start = end + usize::from(end < raw.len());
            let end = value_start + raw[value_start..end].trim_end().len();
            if value_start < end {
                return Some(value_start..end);
            }
        }
        None
    })
}

/// Return the end of the closing delimiter, or keep the continuation
/// state. YAML uses doubled apostrophes; double quotes use backslashes.
fn quote_end(input: &str, quote: u8, triple: bool) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if quote == b'"' && bytes[at] == b'\\' {
            at += 2;
        } else if bytes[at] != quote {
            at += 1;
        } else if triple {
            if bytes[at..].starts_with(&[quote; 3]) {
                // TOML allows one or two extra quotes in the closing run.
                return Some(at + bytes[at..].iter().take_while(|&&b| b == quote).count());
            }
            at += 1;
        } else if quote == b'\'' && bytes.get(at + 1) == Some(&quote) {
            at += 2;
        } else {
            return Some(at + 1);
        }
    }
    None
}

fn mask(
    text: &str,
    mut point: usize,
    ranges: impl IntoIterator<Item = Range<usize>>,
) -> (Cow<'_, str>, usize) {
    let source_point = point;
    let mut out = String::new();
    let mut from = 0;
    for value in ranges {
        out.push_str(&text[from..value.start]);
        let marker_start = out.len();
        out.push_str(MASK);
        if source_point >= value.end {
            point = out.len() + (source_point - value.end);
        } else if source_point >= value.start {
            point = marker_start;
        }
        from = value.end;
    }
    if from == 0 {
        return (Cow::Borrowed(text), point);
    }
    out.push_str(&text[from..]);
    (Cow::Owned(out), point)
}
