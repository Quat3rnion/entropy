use super::ToolError;

#[derive(Clone, Copy)]
struct BytePage<'a> {
    path: &'a str,
    body: &'a str,
    start: u64,
    next: u64,
    total: u64,
    escaped: bool,
}

impl<'a> BytePage<'a> {
    fn parse(output: &'a str) -> Option<Self> {
        let (header, body) = output.split_once('\n')?;
        let (path, range) = header
            .strip_prefix("[read ")?
            .strip_suffix(']')?
            .rsplit_once("; bytes ")?;
        let (range, escaped) = range
            .strip_suffix("; escaped")
            .map_or((range, false), |range| (range, true));
        let (span, total) = range.split_once(" of ")?;
        let (start, next) = span.split_once('-')?;
        let (start, next, total) = (
            start.parse::<u64>().ok()?,
            next.parse::<u64>().ok()?,
            total.parse::<u64>().ok()?,
        );
        if start > next || next > total {
            return None;
        }
        let body = if next < total {
            body.strip_suffix(&continuation(next))?
        } else {
            body.strip_suffix('\n')?
        };
        Some(Self {
            path,
            body,
            start,
            next,
            total,
            escaped,
        })
    }

    fn render(self, source_bytes: usize) -> String {
        let next = self.start + source_bytes as u64;
        let mut output = format!(
            "[read {}; bytes {}-{next} of {}{}]\n{}",
            self.path,
            self.start,
            self.total,
            if self.escaped { "; escaped" } else { "" },
            self.body
        );
        if next < self.total {
            output.push_str(&continuation(next));
        } else {
            output.push('\n');
        }
        output
    }
}

fn continuation(next: u64) -> String {
    format!("\n[tool result truncated; continue with byte_offset {next}]\n")
}

/// Render a readable and reversible tool preview. Offsets describe source
/// bytes, not the display length of escaped control characters.
pub(crate) fn byte_page_model_view(output: &str) -> Option<String> {
    let page = BytePage::parse(output)?;
    if page.escaped || page.body.len() as u64 != page.next - page.start {
        return None;
    }
    let header = crate::tool_text::exact(page.path);
    if !crate::tool_text::has_hidden_controls(page.body) && header.as_ref() == page.path {
        return None;
    }
    Some(page.model_view(&header))
}

impl BytePage<'_> {
    fn model_view(self, path: &str) -> String {
        // Use unambiguous backslash escapes even if a page happens to be JSON.
        let body = crate::tool_text::escape_page_body(self.body);
        BytePage {
            path,
            body: &body,
            escaped: true,
            ..self
        }
        .render(self.body.len())
    }
}

pub(crate) fn repage_tool_result(output: &str, limit: usize) -> Option<String> {
    let page = BytePage::parse(output)?;
    let raw = if page.escaped {
        std::borrow::Cow::Owned(crate::tool_text::decode_page_body(page.body)?)
    } else {
        std::borrow::Cow::Borrowed(page.body)
    };
    if raw.len() as u64 != page.next - page.start {
        return None;
    }
    Some(
        fit_byte_page(page.path, &raw, page.start, page.total, limit, page.escaped).unwrap_or_else(
            |_| {
                let note = "[read byte page omitted: context too small; repeat with max_bytes]";
                if limit < note.len() {
                    "[cut]"[..limit.min(5)].to_owned()
                } else {
                    note.to_owned()
                }
            },
        ),
    )
}

pub(super) fn format_byte_page(
    path: &str,
    text: &str,
    start: u64,
    total: u64,
    limit: usize,
) -> Result<String, ToolError> {
    let path = if path.len() <= 64 {
        format!("{path:?}")
    } else {
        format!("{:?}...", &path[..path.floor_char_boundary(60)])
    };
    fit_byte_page(&path, text, start, total, limit, false)
}

fn fit_byte_page(
    path: &str,
    text: &str,
    start: u64,
    total: u64,
    limit: usize,
    escaped: bool,
) -> Result<String, ToolError> {
    let render = |size| {
        let rendered = if escaped {
            crate::tool_text::escape_page_body(&text[..size])
        } else {
            std::borrow::Cow::Borrowed(&text[..size])
        };
        BytePage {
            path,
            start,
            next: start + size as u64,
            total,
            body: &rendered,
            escaped,
        }
        .render(size)
    };
    let fits = |output: &str| crate::tool_text::model("read", output).len() <= limit;
    let whole = render(text.len());
    if fits(&whole) {
        return Ok(whole);
    }
    let (mut lo, mut hi) = (0, text.len());
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if fits(&render(text.floor_char_boundary(mid))) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let end = text.floor_char_boundary(lo);
    if end == 0 {
        return Err(ToolError::BadArguments(
            "The model's context is too small for a byte page.".into(),
        ));
    }
    Ok(render(end))
}
