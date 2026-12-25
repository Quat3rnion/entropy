//! Checks openui-lang programs with the same acceptance as `parseOpenUI` in
//! `web/src/lib/openui.js`, so that the controller can return a wrong program
//! to the agent. `tests/fixtures/openui_programs.json` keeps the two in step.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

/// Start of the controller message that asks for a corrected block. The panel
/// and the history replay find the message by this text.
pub const CORRECTION_PREFIX: &str = "Interface block check: ";
/// Start of the controller row for a correction request that failed.
pub const FAILED_PREFIX: &str = "Interface block correction failed: ";

const MAX_SOURCE: usize = 200_000;
const MAX_DEPTH: usize = 40;
/// Depth of the program after references are replaced.
const MAX_TREE_DEPTH: usize = 200;
const MAX_NODES: usize = 5000;

/// A program that does not draw. `line` is 0 when no line applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid {
    pub line: usize,
    pub message: String,
}

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

fn error<T>(line: usize, message: impl Into<String>) -> Result<T, Invalid> {
    let message = message.into();
    Err(Invalid {
        line,
        message: if line > 0 {
            format!("line {line}: {message}")
        } else {
            message
        },
    })
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Newline,
    End,
    Str(String),
    Num(f64),
    Id(String),
    Punct(char),
}

fn describe(token: &Token) -> String {
    match token {
        Token::End => "the end".into(),
        Token::Newline => "the end of the line".into(),
        Token::Str(_) => "a string".into(),
        Token::Num(_) => "a number".into(),
        Token::Id(name) => format!("\"{name}\""),
        Token::Punct(c) => format!("\"{c}\""),
    }
}

/// Length of the number at `at`, or 0.
fn number_length(chars: &[char], at: usize) -> usize {
    let get = |i: usize| chars.get(i).copied().filter(|_| i < at + 64);
    let digits = |mut i: usize| {
        while get(i).is_some_and(|c| c.is_ascii_digit()) {
            i += 1;
        }
        i
    };
    let mut i = at;
    if get(i) == Some('-') {
        i += 1;
    }
    let whole = digits(i);
    if whole > i {
        i = whole;
        if get(i) == Some('.') {
            i = digits(i + 1);
        }
    } else if get(i) == Some('.') && get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
        i = digits(i + 1);
    } else {
        return 0;
    }
    if matches!(get(i), Some('e' | 'E')) {
        let mut exponent = i + 1;
        if matches!(get(exponent), Some('+' | '-')) {
            exponent += 1;
        }
        let end = digits(exponent);
        if end > exponent {
            i = end;
        }
    }
    i - at
}

fn tokenize(source: &str) -> Result<Vec<(Token, usize)>, Invalid> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let (mut i, mut line, mut depth) = (0, 1, 0usize);
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\n' => {
                if depth == 0 {
                    out.push((Token::Newline, line));
                }
                line += 1;
                i += 1;
            }
            ' ' | '\t' | '\r' => i += 1,
            '#' => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '"' | '\'' => {
                let start = line;
                let mut text = String::new();
                i += 1;
                loop {
                    let Some(&d) = chars.get(i) else {
                        return error(start, "the string is not closed");
                    };
                    if d == '\n' {
                        return error(start, "the string is not closed before the end of the line");
                    }
                    if d == c {
                        i += 1;
                        break;
                    }
                    if d != '\\' {
                        text.push(d);
                        i += 1;
                        continue;
                    }
                    let escaped = chars.get(i + 1).copied();
                    i += 2;
                    match escaped {
                        Some('n') => text.push('\n'),
                        Some('t') => text.push('\t'),
                        Some('r') => text.push('\r'),
                        Some('u') => {
                            let hex: String = chars.iter().skip(i).take(4).collect();
                            if hex.len() != 4 || !hex.chars().all(|h| h.is_ascii_hexdigit()) {
                                return error(line, "bad \\u escape");
                            }
                            let code = u32::from_str_radix(&hex, 16).unwrap_or_default();
                            text.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                            i += 4;
                        }
                        Some(other) => text.push(other),
                        None => return error(start, "the string is not closed"),
                    }
                }
                // The token keeps the line on which the string ends.
                out.push((Token::Str(text), line));
            }
            _ => {
                let length = number_length(&chars, i);
                if length > 0 {
                    let text: String = chars[i..i + length].iter().collect();
                    out.push((Token::Num(text.parse().unwrap_or(f64::MAX)), line));
                    i += length;
                } else if c.is_ascii_alphabetic() || c == '_' {
                    let name: String = chars[i..]
                        .iter()
                        .take(256)
                        .take_while(|c| c.is_ascii_alphanumeric() || **c == '_')
                        .collect();
                    i += name.len();
                    out.push((Token::Id(name), line));
                } else if "([{)]},:=".contains(c) {
                    if "([{".contains(c) {
                        depth += 1;
                    } else if ")]}".contains(c) {
                        depth = depth.saturating_sub(1);
                    }
                    out.push((Token::Punct(c), line));
                    i += 1;
                } else {
                    let quoted = serde_json::to_string(&c.to_string()).unwrap_or_default();
                    return error(line, format!("unexpected character {quoted}"));
                }
            }
        }
    }
    out.push((Token::Newline, line));
    out.push((Token::End, line));
    Ok(out)
}

/// A reference copies its definition, so strings are shared.
#[derive(Debug, Clone)]
enum Value {
    Str(Rc<str>),
    Num(f64),
    Bool(bool),
    Null,
    Array(Vec<Value>),
    Object(Vec<(Rc<str>, Value)>),
    Call {
        name: Rc<str>,
        args: Vec<Value>,
        line: usize,
    },
    Reference {
        name: String,
        line: usize,
    },
}

struct Parser {
    tokens: Vec<(Token, usize)>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        &self.tokens[self.at.min(self.tokens.len() - 1)].0
    }
    fn line(&self) -> usize {
        self.tokens[self.at.min(self.tokens.len() - 1)].1
    }
    fn next(&mut self) -> (Token, usize) {
        let token = self.tokens[self.at.min(self.tokens.len() - 1)].clone();
        self.at += 1;
        token
    }
    fn is(&self, c: char) -> bool {
        *self.peek() == Token::Punct(c)
    }
    fn expect(&mut self, c: char, what: &str) -> Result<(), Invalid> {
        if !self.is(c) {
            return error(
                self.line(),
                format!("expected {what}, found {}", describe(self.peek())),
            );
        }
        self.at += 1;
        Ok(())
    }

    fn value(&mut self, depth: usize) -> Result<Value, Invalid> {
        if depth > MAX_DEPTH {
            return error(self.line(), "the program nests too deeply");
        }
        let line = self.line();
        match self.peek().clone() {
            Token::Str(text) => {
                self.at += 1;
                Ok(Value::Str(text.into()))
            }
            Token::Num(number) => {
                self.at += 1;
                Ok(Value::Num(number))
            }
            Token::Punct('[') => {
                self.at += 1;
                let mut items = Vec::new();
                while !self.is(']') {
                    items.push(self.value(depth + 1)?);
                    if !self.is(']') {
                        self.expect(',', "\",\" or \"]\"")?;
                    }
                }
                self.at += 1;
                Ok(Value::Array(items))
            }
            Token::Punct('{') => {
                self.at += 1;
                let mut entries = Vec::new();
                while !self.is('}') {
                    let line = self.line();
                    let key = match self.peek() {
                        Token::Id(key) | Token::Str(key) => Rc::from(key.as_str()),
                        other => {
                            return error(
                                line,
                                format!("expected an object key, found {}", describe(other)),
                            )
                        }
                    };
                    self.at += 1;
                    self.expect(':', "\":\"")?;
                    entries.push((key, self.value(depth + 1)?));
                    if !self.is('}') {
                        self.expect(',', "\",\" or \"}\"")?;
                    }
                }
                self.at += 1;
                Ok(Value::Object(entries))
            }
            Token::Id(name) => {
                self.at += 1;
                match name.as_str() {
                    "true" => return Ok(Value::Bool(true)),
                    "false" => return Ok(Value::Bool(false)),
                    "null" => return Ok(Value::Null),
                    _ => {}
                }
                if !self.is('(') {
                    return Ok(Value::Reference { name, line });
                }
                self.at += 1;
                let mut args = Vec::new();
                while !self.is(')') {
                    if let Token::Id(named) = self.peek() {
                        if self.tokens.get(self.at + 1).map(|t| &t.0) == Some(&Token::Punct(':')) {
                            return error(
                                self.line(),
                                format!("named arguments are not supported ({named}: ...); pass the arguments in order"),
                            );
                        }
                    }
                    args.push(self.value(depth + 1)?);
                    if !self.is(')') {
                        self.expect(',', "\",\" or \")\"")?;
                    }
                }
                self.at += 1;
                Ok(Value::Call {
                    name: name.into(),
                    args,
                    line,
                })
            }
            other => error(
                line,
                format!("expected a value, found {}", describe(&other)),
            ),
        }
    }
}

struct Resolver<'a> {
    definitions: &'a HashMap<String, Value>,
    stack: Vec<String>,
    count: usize,
}

impl Resolver<'_> {
    fn resolve(&mut self, value: &Value, depth: usize, line: usize) -> Result<Value, Invalid> {
        self.count += 1;
        if self.count > MAX_NODES {
            return error(0, "the program is too large");
        }
        if depth > MAX_TREE_DEPTH {
            return error(line, "the program nests too deeply");
        }
        Ok(match value {
            Value::Array(items) => Value::Array(self.list(items, depth, line)?),
            Value::Object(entries) => {
                let mut out = Vec::with_capacity(entries.len());
                for (key, value) in entries {
                    out.push((key.clone(), self.resolve(value, depth + 1, line)?));
                }
                Value::Object(out)
            }
            Value::Call { name, args, line } => Value::Call {
                name: name.clone(),
                args: self.list(args, depth, *line)?,
                line: *line,
            },
            Value::Reference { name, line } => {
                let definitions = self.definitions;
                let Some(definition) = definitions.get(name) else {
                    return error(*line, format!("unknown name {name}"));
                };
                if self.stack.contains(name) {
                    let chain = format!("{} -> {name}", self.stack.join(" -> "));
                    return error(*line, format!("{name} refers to itself ({chain})"));
                }
                self.stack.push(name.clone());
                let resolved = self.resolve(definition, depth + 1, *line)?;
                self.stack.pop();
                resolved
            }
            other => other.clone(),
        })
    }

    fn list(&mut self, items: &[Value], depth: usize, line: usize) -> Result<Vec<Value>, Invalid> {
        items
            .iter()
            .map(|item| self.resolve(item, depth + 1, line))
            .collect()
    }
}

/// The text of a field name. A name that is not a scalar is not compared.
fn field_name(value: Option<&Value>, id: usize) -> Option<Cow<'_, str>> {
    let name = match value {
        None | Some(Value::Null) => Cow::Borrowed(""),
        Some(Value::Str(text)) => Cow::Borrowed(text.trim()),
        Some(Value::Num(number)) => number.to_string().into(),
        Some(Value::Bool(flag)) => flag.to_string().into(),
        Some(_) => return None,
    };
    Some(if name.is_empty() {
        format!("field{id}").into()
    } else {
        name
    })
}

fn list(value: Option<&Value>) -> &[Value] {
    match value {
        None | Some(Value::Null) => &[],
        Some(Value::Array(items)) => items,
        Some(other) => std::slice::from_ref(other),
    }
}

/// What the panel does with the tree: the components it does not know and the
/// names of the input fields.
#[derive(Default)]
struct Tree<'a> {
    next: usize,
    fields: Vec<Cow<'a, str>>,
    unsupported: Option<(String, usize)>,
}

impl<'a> Tree<'a> {
    fn children(&mut self, value: Option<&'a Value>) {
        for child in list(value) {
            self.node(child);
        }
    }

    fn node(&mut self, value: &'a Value) {
        let id = self.next;
        self.next += 1;
        let Value::Call { name, args, line } = value else {
            return;
        };
        match &**name {
            "Stack" | "Row" => self.children(args.first()),
            "Card" | "Details" | "Tab" => self.children(args.get(1)),
            "Tabs" => {
                for tab in list(args.first()) {
                    if matches!(tab, Value::Call { name, .. } if &**name == "Tab") {
                        self.node(tab);
                    } else {
                        self.next += 1;
                        self.node(tab);
                    }
                }
            }
            "Choice" | "Input" | "DateInput" | "Slider" => {
                self.fields.extend(field_name(args.first(), id));
            }
            "Text" | "Badge" | "Callout" | "KeyValue" | "Table" | "Stat" | "Progress" | "Steps"
            | "BarChart" | "LineChart" | "Series" | "Button" => {}
            _ => {
                self.unsupported.get_or_insert((name.to_string(), *line));
            }
        }
    }
}

/// Accepts a program that the panel draws completely.
pub fn check(source: &str) -> Result<(), Invalid> {
    if source.trim().is_empty() {
        return error(0, "the program is empty");
    }
    if source.encode_utf16().count() > MAX_SOURCE {
        return error(0, "the program is larger than 200,000 characters");
    }
    let mut parser = Parser {
        tokens: tokenize(source)?,
        at: 0,
    };
    let mut definitions = HashMap::new();
    let mut order = Vec::new();
    while *parser.peek() != Token::End {
        if *parser.peek() == Token::Newline {
            parser.at += 1;
            continue;
        }
        let (token, line) = parser.next();
        let Token::Id(name) = token else {
            return error(line, format!("expected a name, found {}", describe(&token)));
        };
        parser.expect('=', "\"=\"")?;
        if definitions.contains_key(&name) {
            return error(line, format!("{name} is defined twice"));
        }
        let value = parser.value(0)?;
        definitions.insert(name.clone(), value);
        order.push(name);
        if !matches!(parser.peek(), Token::Newline | Token::End) {
            return error(
                parser.line(),
                format!(
                    "expected the end of the line after the statement, found {}",
                    describe(parser.peek())
                ),
            );
        }
    }
    let Some(root) = definitions.get("root") else {
        let found = if order.is_empty() {
            String::new()
        } else {
            format!(" (found {})", order[..order.len().min(3)].join(", "))
        };
        return error(
            0,
            format!("no root statement; start with root = Stack([...]){found}"),
        );
    };
    let root = Resolver {
        definitions: &definitions,
        stack: vec!["root".into()],
        count: 0,
    }
    .resolve(root, 0, 0)?;
    let mut tree = Tree::default();
    tree.node(&root);
    let mut seen = HashSet::new();
    for name in &tree.fields {
        if !seen.insert(name.as_ref()) {
            return error(0, format!("the field name {name} is used twice"));
        }
    }
    match tree.unsupported {
        Some((name, line)) => error(line, format!("unsupported component {name}")),
        None => Ok(()),
    }
}

/// The closed openui-lang fences of a reply, as `splitOpenUI` finds them.
pub fn blocks(markdown: &str) -> Vec<String> {
    fn fence(line: &str) -> Option<(char, usize, &str)> {
        let body = line.trim_start_matches(' ');
        if line.len() - body.len() > 3 {
            return None;
        }
        let mark = body.chars().next().filter(|c| matches!(c, '`' | '~'))?;
        let rest = body.trim_start_matches(mark);
        let length = body.len() - rest.len();
        (length >= 3).then_some((mark, length, rest))
    }
    let lines: Vec<&str> = markdown.split('\n').collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let Some((mark, length, rest)) = fence(lines[i]).filter(|f| !f.2.contains('`')) else {
            i += 1;
            continue;
        };
        let closes = |line: &&str| {
            fence(line)
                .is_some_and(|(m, n, rest)| m == mark && n >= length && rest.trim().is_empty())
        };
        let end = lines[i + 1..].iter().position(closes).map(|at| i + 1 + at);
        let info = rest.split_whitespace().next().unwrap_or_default();
        if let Some(end) = end.filter(|_| info.eq_ignore_ascii_case("openui-lang")) {
            out.push(lines[i + 1..end].join("\n"));
        }
        i = end.map_or(lines.len(), |end| end + 1);
    }
    out
}

/// The message that asks the agent to correct its reply, or `None` when the
/// panel can draw every block.
pub fn correction(reply: &str) -> Option<String> {
    let wrong: Vec<String> = blocks(reply)
        .iter()
        .enumerate()
        .filter_map(|(at, source)| {
            check(source)
                .err()
                .map(|invalid| format!("block {} ({invalid})", at + 1))
        })
        .collect();
    let (object, noun) = match wrong.len() {
        0 => return None,
        1 => ("it", "block"),
        _ => ("them", "blocks"),
    };
    Some(format!(
        "{CORRECTION_PREFIX}the panel cannot draw openui-lang {} of your last reply. Correct {object} and send only the corrected {noun} in openui-lang fences. Do not repeat the other text.",
        wrong.join(", ")
    ))
}

/// The model saw a recorded correction request as a user message. Other
/// `system` rows of a transcript are not part of the history.
pub(crate) fn replayed(row: &str) -> Option<crate::agent::ModelMessage> {
    row.starts_with(CORRECTION_PREFIX)
        .then(|| crate::agent::ModelMessage::User(row.to_owned()))
}
