//! Tool output views. Do not use these helpers on recorded results, tool
//! arguments, paths passed to operations, or raw logs.

use std::borrow::Cow;
use std::fmt::Write;
use std::sync::LazyLock;

fn selected(ch: char) -> bool {
    matches!(
        ch,
        '\u{0000}'..='\u{0008}'
            | '\u{000b}'..='\u{001f}'
            | '\u{007f}'..='\u{009f}'
            | '\u{00ad}'
            | '\u{061c}'
            | '\u{180e}'
            | '\u{200b}'
            | '\u{200e}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206f}'
            | '\u{feff}'
    )
}

pub(crate) fn has_hidden_controls(text: &str) -> bool {
    text.chars().any(selected)
}

pub(crate) fn escape_page_body(text: &str) -> Cow<'_, str> {
    if !text.contains('\\') {
        return escape(text, true, false);
    }
    if has_hidden_controls(text) {
        return escape(text, true, false);
    }
    Cow::Owned(text.replace('\\', "\\\\"))
}

pub(crate) fn decode_page_body(body: &str) -> Option<String> {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next()? {
            '\\' => out.push('\\'),
            'u' => {
                let mut value = 0;
                for _ in 0..4 {
                    value = value * 16 + chars.next()?.to_digit(16)?;
                }
                out.push(char::from_u32(value)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// Remove selected controls from known prose. Keep tabs, line feeds, joiners,
/// variation selectors, combining marks and other language content.
pub fn prose(text: &str) -> Cow<'_, str> {
    if text.chars().any(selected) {
        Cow::Owned(text.chars().filter(|&ch| !selected(ch)).collect())
    } else {
        Cow::Borrowed(text)
    }
}

/// Expose selected controls in exact or untyped output as `\uNNNN`.
/// Preserve JSON string values and lexemes. For non-JSON text that needs
/// escapes, double literal backslashes to distinguish them from escapes.
/// Text without raw selected characters passes through unchanged.
pub fn exact(text: &str) -> Cow<'_, str> {
    if !text.chars().any(selected) {
        return Cow::Borrowed(text);
    }
    // Validate the grammar without building a Value or converting numbers.
    let json = serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok();
    escape(text, !json, json)
}

fn escape(text: &str, double_backslashes: bool, json: bool) -> Cow<'_, str> {
    if !text.chars().any(selected) {
        return Cow::Borrowed(text);
    }
    let mut view = String::with_capacity(text.len());
    for ch in text.chars() {
        if selected(ch) {
            // CR is the only selected scalar that can be JSON whitespace;
            // it cannot appear raw inside a JSON string.
            if !json || ch != '\r' {
                write!(view, "\\u{:04x}", ch as u32).expect("write to String");
            }
        } else {
            if ch == '\\' && double_backslashes {
                view.push('\\');
            }
            view.push(ch);
        }
    }
    Cow::Owned(view)
}

/// Escape the serialized JSON for an SSE event without changing what its
/// clients decode. They still need the original text to parse tool formats.
pub(crate) fn json_wire(json: &str) -> Cow<'_, str> {
    escape(json, false, true)
}

/// A text-only view of a tool result for clients that will not receive its
/// typed data. Keep producer JSON envelopes and Markdown syntax intact.
pub fn model<'a>(name: &str, text: &'a str) -> Cow<'a, str> {
    if !text.chars().any(selected) {
        return Cow::Borrowed(text);
    }
    if name == "read" {
        if let Some(page) = crate::tools::byte_page_model_view(text) {
            return Cow::Owned(page);
        }
    }
    if name == "web_fetch" {
        if let Some(page) = crate::web_fetch::page_model_view(text) {
            return Cow::Owned(page);
        }
    }
    let (header, content) = match text
        .split_once('\n')
        .filter(|(header, _)| header.starts_with("unconfined: "))
    {
        Some((header, content)) => (&text[..header.len() + 1], content),
        None => ("", text),
    };
    if matches!(
        name,
        "managed_shell" | "shell" | "bash" | "tests" | "run_tests" | "diagnostics"
    ) {
        // Match the Web formatter's CSI and OSC styling sequences. Remove
        // styling before escaping remaining controls, not from stored output.
        static ANSI: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
            regex_lite::Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07")
                .expect("fixed ANSI pattern")
        });
        return match ANSI.replace_all(text, "") {
            Cow::Borrowed(text) => exact(text),
            Cow::Owned(text) => Cow::Owned(exact(&text).into_owned()),
        };
    }
    let prefix = match name {
        "mcp" => crate::tools::MCP_OUTPUT_PREFIX,
        "web_fetch" => crate::web_fetch::PAGE_OUTPUT_PREFIX,
        _ if name.starts_with("plugin_") => crate::tools::PLUGIN_OUTPUT_PREFIX,
        _ => return exact(text),
    };
    let Some(body) = content.strip_prefix(prefix) else {
        return exact(text);
    };
    let (json, suffix) = if name == "web_fetch" {
        let Some((json, suffix)) = body.split_once("\n\n") else {
            return exact(text);
        };
        (json, Some(suffix))
    } else {
        (body, None)
    };
    if serde_json::from_str::<serde::de::IgnoredAny>(json).is_err() {
        return exact(text);
    }
    let mut view = format!("{}{prefix}{}", prose(header), json_wire(json));
    if let Some(suffix) = suffix {
        view.push_str("\n\n");
        let structured = serde_json::from_str::<serde_json::Value>(json)
            .ok()
            .and_then(|meta| {
                let mime = meta["content_type"]
                    .as_str()?
                    .split(';')
                    .next()?
                    .trim()
                    .to_ascii_lowercase();
                Some(
                    matches!(
                        mime.as_str(),
                        "text/html" | "application/xhtml+xml" | "application/json"
                    ) || mime.ends_with("+json"),
                )
            })
            .unwrap_or(false);
        if structured {
            // A JSON excerpt may start or end inside a string, not at a
            // document boundary. Do not rewrite its existing escapes.
            view.push_str(&escape(suffix, false, false));
        } else {
            view.push_str(&exact(suffix));
        }
    }
    Cow::Owned(view)
}
