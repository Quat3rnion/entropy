//! Structure-aware chunking of normalized Markdown text.
//!
//! Pure code over text: no network, no model. Rules come from
//! `docs/docs-cache-design.md`:
//!
//! * Split at headings; every chunk records its heading path. Only ATX
//!   headings (`#` through `######`) are recognized; the Markdown converter
//!   in `web_fetch` produces them.
//! * A fenced code block stays in one chunk when it fits; otherwise it splits
//!   at blank lines inside the fence and the parts are marked continuations.
//! * A chunk stays at or under 4 KiB of text. An oversized paragraph splits at
//!   line or sentence ends. Never split inside a URL or a table row.
//! * `byte_start` and `byte_end` point into the original page body, so a
//!   result links back to its source honestly and paged.

/// Hard size bound for one chunk of text.
pub(crate) const MAX_CHUNK_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chunk {
    /// Heading levels from the document root to the chunk, e.g.
    /// `["Guide", "Installing", "Offline mode"]`.
    pub heading_path: Vec<String>,
    pub text: String,
    pub byte_start: usize,
    pub byte_end: usize,
    /// True when the chunk continues an earlier split of the same block.
    pub continuation: bool,
}

/// Split normalized Markdown into searchable chunks. An empty or
/// whitespace-only body yields no chunks.
pub(crate) fn chunk_markdown(body: &str) -> Vec<Chunk> {
    Chunker::new(body).run()
}

#[derive(Clone, Copy)]
struct Line<'a> {
    text: &'a str,
    start: usize,
    end: usize,
}

struct Chunker<'a> {
    body: &'a str,
    lines: Vec<Line<'a>>,
    chunks: Vec<Chunk>,
    headings: Vec<String>,
    /// Byte span of the pending plain block, if any.
    block: Option<(usize, usize)>,
    /// Active fenced code block, if any.
    fence: Option<Fence<'a>>,
}

struct Fence<'a> {
    marker: char,
    width: usize,
    /// Byte span of the opening fence line.
    open: (usize, usize),
    /// Content lines between the fences.
    content: Vec<Line<'a>>,
    /// Byte span of the closing fence line, when present.
    close: Option<(usize, usize)>,
}

impl<'a> Chunker<'a> {
    fn new(body: &'a str) -> Self {
        let mut lines = Vec::new();
        let mut start = 0;
        for piece in body.split_inclusive('\n') {
            let end = start + piece.len();
            let text = piece.strip_suffix('\n').unwrap_or(piece);
            lines.push(Line { text, start, end });
            start = end;
        }
        Self {
            body,
            lines,
            chunks: Vec::new(),
            headings: Vec::new(),
            block: None,
            fence: None,
        }
    }

    fn run(mut self) -> Vec<Chunk> {
        for index in 0..self.lines.len() {
            let line = self.lines[index];
            if self.fence.is_some() {
                let closing = {
                    let fence = self.fence.as_ref().expect("open fence");
                    closes_fence(line.text, fence.marker, fence.width)
                };
                if closing {
                    let mut fence = self.fence.take().expect("open fence");
                    fence.close = Some((line.start, line.end));
                    self.flush_fence(fence);
                } else {
                    self.fence.as_mut().expect("open fence").content.push(line);
                }
                continue;
            }
            if let Some((marker, width)) = opens_fence(line.text) {
                self.flush_block();
                self.fence = Some(Fence {
                    marker,
                    width,
                    open: (line.start, line.end),
                    content: Vec::new(),
                    close: None,
                });
                continue;
            }
            if let Some(title) = atx_heading(line.text) {
                self.flush_block();
                let level = line.text.len() - line.text.trim_start_matches('#').len();
                self.headings.truncate(level - 1);
                self.headings.push(title);
                continue;
            }
            if line.text.trim().is_empty() {
                self.flush_block();
                continue;
            }
            match self.block {
                Some((start, _)) => self.block = Some((start, line.end)),
                None => self.block = Some((line.start, line.end)),
            }
        }
        if let Some(fence) = self.fence.take() {
            self.flush_fence(fence);
        }
        self.flush_block();
        self.chunks
    }

    fn flush_block(&mut self) {
        let Some((start, end)) = self.block.take() else {
            return;
        };
        let span = &self.body[start..end];
        if span.trim().is_empty() {
            return;
        }
        for (part_start, part_end, continuation) in split_lines(span, start, MAX_CHUNK_BYTES) {
            self.chunks.push(Chunk {
                heading_path: self.headings.clone(),
                text: self.body[part_start..part_end].to_owned(),
                byte_start: part_start,
                byte_end: part_end,
                continuation,
            });
        }
    }

    fn flush_fence(&mut self, fence: Fence<'a>) {
        let headings = self.headings.clone();
        let whole_end = fence.close.map(|(_, end)| end).unwrap_or_else(|| {
            self.lines
                .last()
                .map(|line| line.end)
                .unwrap_or(fence.open.1)
        });
        let whole = &self.body[fence.open.0..whole_end];
        if whole.len() <= MAX_CHUNK_BYTES {
            self.chunks.push(Chunk {
                heading_path: headings,
                text: whole.to_owned(),
                byte_start: fence.open.0,
                byte_end: whole_end,
                continuation: false,
            });
            return;
        }
        // Too large for one chunk: split at the blank lines inside the fence,
        // then pack whole segments under the size bound. Every part keeps its
        // fence markers so each part stays readable Markdown.
        let open_line = &self.body[fence.open.0..fence.open.1];
        let close_line = fence
            .close
            .map(|(start, end)| &self.body[start..end])
            .unwrap_or("");
        let overhead = open_line.len() + close_line.len() + 2;
        let mut parts: Vec<(Vec<Line<'a>>, usize, usize)> = Vec::new();
        let mut current: Vec<Line<'a>> = Vec::new();
        let mut current_bytes = overhead;
        let mut current_start = 0;
        let mut current_end = 0;
        for segment in split_at_blank_lines(&fence.content) {
            let segment_bytes: usize = segment.iter().map(|line| line.text.len() + 1).sum();
            if segment_bytes + overhead > MAX_CHUNK_BYTES {
                // One segment alone is oversized: flush what we have, then
                // split the segment at its line boundaries.
                if !current.is_empty() {
                    parts.push((std::mem::take(&mut current), current_start, current_end));
                    current_bytes = overhead;
                }
                let first = segment[0].start;
                let last = segment[segment.len() - 1].end;
                let segment_text = &self.body[first..last];
                for (part_start, part_end, _) in split_lines(segment_text, first, MAX_CHUNK_BYTES) {
                    parts.push((
                        lines_of(&self.body, part_start, part_end),
                        part_start,
                        part_end,
                    ));
                }
                continue;
            }
            let with_separator = if current.is_empty() {
                segment_bytes
            } else {
                segment_bytes + 1
            };
            if current_bytes + with_separator > MAX_CHUNK_BYTES && !current.is_empty() {
                parts.push((std::mem::take(&mut current), current_start, current_end));
                current_bytes = overhead;
            }
            if current.is_empty() {
                current_start = segment[0].start;
            } else {
                // Keep one blank line between segments inside a part.
                current.push(Line {
                    text: "",
                    start: current_end,
                    end: current_end,
                });
                current_bytes += 1;
            }
            current_end = segment[segment.len() - 1].end;
            current.extend(segment);
            current_bytes += segment_bytes;
        }
        if !current.is_empty() {
            parts.push((current, current_start, current_end));
        }
        for (index, (lines, start, end)) in parts.into_iter().enumerate() {
            let mut text = String::from(open_line);
            for line in &lines {
                text.push_str(line.text);
                text.push('\n');
            }
            text.push_str(close_line);
            self.chunks.push(Chunk {
                heading_path: headings.clone(),
                text,
                byte_start: start,
                byte_end: end,
                continuation: index > 0,
            });
        }
    }
}

/// Rebuild source lines covering a byte span of the body. Used when an
/// oversized fence segment splits at line boundaries.
fn lines_of<'b>(body: &'b str, start: usize, end: usize) -> Vec<Line<'b>> {
    let mut lines = Vec::new();
    let mut at = start;
    while at < end {
        let next = body[at..end]
            .find('\n')
            .map_or(end, |offset| at + offset + 1);
        let text = body[at..next].strip_suffix('\n').unwrap_or(&body[at..next]);
        lines.push(Line {
            text,
            start: at,
            end: next,
        });
        at = next;
    }
    lines
}

/// Split content lines at runs of blank lines. Blank lines themselves are
/// separators, not content.
fn split_at_blank_lines<'a>(content: &[Line<'a>]) -> Vec<Vec<Line<'a>>> {
    let mut segments: Vec<Vec<Line<'a>>> = Vec::new();
    let mut current: Vec<Line<'a>> = Vec::new();
    for line in content {
        if line.text.trim().is_empty() {
            if !current.is_empty() {
                segments.push(std::mem::take(&mut current));
            }
        } else {
            current.push(*line);
        }
    }
    if !current.is_empty() {
        segments.push(current);
    }
    segments
}

fn opens_fence(text: &str) -> Option<(char, usize)> {
    let indent = text.len() - text.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let trimmed = &text[indent..];
    let marker = trimmed.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let width = trimmed.chars().take_while(|&c| c == marker).count();
    (width >= 3).then_some((marker, width))
}

fn closes_fence(text: &str, marker: char, width: usize) -> bool {
    let trimmed = text.trim_start();
    let run = trimmed.chars().take_while(|&c| c == marker).count();
    run >= width && trimmed[run..].trim().is_empty()
}

fn atx_heading(text: &str) -> Option<String> {
    let hashes = text.chars().take_while(|&c| c == '#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &text[hashes..];
    if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim_end();
    (!title.is_empty()).then(|| title.to_owned())
}

/// Split one block of source text into verbatim pieces of at most `limit`
/// bytes, cutting at line boundaries. Pieces after the first are
/// continuations. Returns absolute byte spans in the body.
fn split_lines(span: &str, base: usize, limit: usize) -> Vec<(usize, usize, bool)> {
    if span.len() <= limit {
        return vec![(base, base + span.len(), false)];
    }
    let mut pieces: Vec<(usize, usize, bool)> = Vec::new();
    let mut at = 0;
    let mut group_start: Option<usize> = None;
    let mut group_end = 0;
    while at < span.len() {
        let line_end = span[at..]
            .find('\n')
            .map_or(span.len(), |offset| at + offset + 1);
        let line = &span[at..line_end];
        if line.len() > limit {
            if let Some(start) = group_start.take() {
                pieces.push((base + start, base + group_end, !pieces.is_empty()));
            }
            for (start, end, continuation) in split_oversized_line(line, base + at, limit) {
                pieces.push((start, end, continuation || !pieces.is_empty()));
            }
            at = line_end;
            continue;
        }
        match group_start {
            None => {
                group_start = Some(at);
                group_end = line_end;
            }
            Some(start) if group_end - start + line.len() <= limit => {
                group_end = line_end;
            }
            Some(start) => {
                pieces.push((base + start, base + group_end, !pieces.is_empty()));
                group_start = Some(at);
                group_end = line_end;
            }
        }
        at = line_end;
    }
    if let Some(start) = group_start {
        pieces.push((base + start, base + group_end, !pieces.is_empty()));
    }
    pieces
}

/// Split one oversized line (no newline inside) into pieces of at most
/// `limit` bytes. Table rows cut at cell boundaries; other lines cut at
/// sentence ends, then at safe whitespace. A URL that runs past the bound
/// starts a piece and stays whole, even past the bound, so it never breaks.
fn split_oversized_line(text: &str, base: usize, limit: usize) -> Vec<(usize, usize, bool)> {
    let table_row = text.starts_with('|');
    let urls = url_ranges(text);
    let mut pieces = Vec::new();
    let mut start = 0;
    while text.len() - start > limit {
        let bound = start + limit;
        if let Some(&(url_start, url_end)) = urls.iter().find(|(s, _)| *s >= start) {
            if url_start <= bound && url_end > bound {
                // This URL runs past the bound: give it a whole piece.
                if url_start > start {
                    pieces.push((base + start, base + url_start, !pieces.is_empty()));
                }
                pieces.push((base + url_start, base + url_end, !pieces.is_empty()));
                start = url_end;
                continue;
            }
        }
        let window = &text[start..][..text[start..].floor_char_boundary(limit)];
        let cut = safe_cut(window, table_row);
        if cut == 0 {
            break;
        }
        let end = start + cut;
        pieces.push((base + start, base + end, !pieces.is_empty()));
        start = end;
    }
    let rest = &text[start..];
    if !rest.is_empty() {
        pieces.push((base + start, base + text.len(), !pieces.is_empty()));
    }
    pieces
}

fn safe_cut(window: &str, table_row: bool) -> usize {
    let urls = url_ranges(window);
    let inside_url = |at: usize| urls.iter().any(|(start, end)| *start < at && at < *end);
    let bytes = window.as_bytes();
    // Table rows cut at cell boundaries so rows stay intact.
    if table_row {
        let mut found = window.rfind('|');
        while let Some(at) = found {
            if !inside_url(at + 1) {
                return at + 1;
            }
            found = window[..at].rfind('|');
        }
    }
    // Sentence end: the last period followed by whitespace, outside any URL.
    let mut best = None;
    let mut at = 1;
    while at < bytes.len() {
        if bytes[at - 1] == b'.' && bytes[at].is_ascii_whitespace() && !inside_url(at) {
            best = Some(at);
        }
        at += 1;
    }
    if let Some(cut) = best {
        return cut;
    }
    // Safe whitespace: the last whitespace outside any URL.
    let mut at = window.len();
    while at > 0 {
        at -= 1;
        if bytes[at].is_ascii_whitespace() && !inside_url(at) {
            return at;
        }
    }
    // Nothing safe: cut at a character boundary.
    window.len()
}

/// Byte ranges of http and https URLs in `text`.
fn url_ranges(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut ranges = Vec::new();
    let mut at = 0;
    while at + 7 <= bytes.len() {
        // Byte-level checks: an ASCII scheme can only match at a character
        // boundary, so slicing the string afterwards is safe even when the
        // scan steps through multi-byte text one byte at a time.
        let scheme_len = if bytes[at..].starts_with(b"https://") {
            8
        } else if bytes[at..].starts_with(b"http://") {
            7
        } else {
            at += 1;
            continue;
        };
        let end = text[at + scheme_len..]
            .find(char::is_whitespace)
            .map_or(text.len(), |offset| at + scheme_len + offset);
        ranges.push((at, end));
        at = end.max(at + 1);
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_page_has_no_chunks() {
        assert!(chunk_markdown("").is_empty());
        assert!(chunk_markdown("\n  \n\n").is_empty());
    }

    #[test]
    fn headings_become_a_path_not_a_chunk() {
        let body = "# Guide\n\n## Installing\n\nRun the installer now.\n";
        let chunks = chunk_markdown(body);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].heading_path, ["Guide", "Installing"]);
        assert_eq!(chunks[0].text, "Run the installer now.\n");
        assert!(!chunks[0].continuation);
    }

    #[test]
    fn a_fitting_code_fence_stays_in_one_chunk() {
        let body = "```sh\nexport TOKEN=1\n```\n";
        let chunks = chunk_markdown(body);
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].text, body);
    }

    #[test]
    fn an_oversized_fence_splits_at_blank_lines_and_marks_continuations() {
        let mut body = String::from("```\n");
        for index in 0..400 {
            body.push_str(&format!("line {index} of the fenced block\n\n"));
        }
        body.push_str("```\n");
        let chunks = chunk_markdown(&body);
        assert!(chunks.len() > 1, "the fence must split");
        assert!(!chunks[0].continuation);
        assert!(chunks.iter().skip(1).all(|chunk| chunk.continuation));
        for chunk in &chunks {
            assert!(chunk.text.len() <= MAX_CHUNK_BYTES);
            assert!(chunk.text.starts_with("```"));
        }
        assert!(chunks[0].byte_start < chunks[0].byte_end);
    }

    #[test]
    fn an_oversized_paragraph_splits_at_line_ends_and_covers_the_source() {
        let mut body = String::from("# Guide\n\n");
        for index in 0..300 {
            body.push_str(&format!("Sentence number {index} ends the line.\n"));
        }
        let chunks = chunk_markdown(&body);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(chunk.text.len() <= MAX_CHUNK_BYTES);
        }
        // The pieces cover the block span without gaps or overlap.
        let mut expected = None;
        for chunk in &chunks {
            if let Some(previous) = expected {
                assert_eq!(chunk.byte_start, previous, "pieces must be contiguous");
            }
            expected = Some(chunk.byte_end);
        }
        assert_eq!(expected, Some(body.len()));
    }

    #[test]
    fn an_oversized_sentence_never_splits_a_url() {
        let url = format!("https://example.invalid/{}", "a".repeat(5000));
        let chunks = chunk_markdown(&format!("See {url} for details.\n"));
        assert!(chunks.iter().any(|chunk| chunk.text.contains(&url)));
    }

    #[test]
    fn an_oversized_table_row_splits_at_cell_boundaries() {
        let mut row = String::from("|");
        for index in 0..600 {
            row.push_str(&format!(" cell number {index} |"));
        }
        let chunks = chunk_markdown(&format!("{row}\n"));
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(chunk.text.trim_end().ends_with('|'));
        }
    }

    #[test]
    fn byte_offsets_point_into_the_source_body() {
        let body = "# Guide\n\nFirst paragraph text.\n\nSecond paragraph text.\n";
        let chunks = chunk_markdown(body);
        assert_eq!(chunks.len(), 2);
        assert_eq!(
            &body[chunks[0].byte_start..chunks[0].byte_end],
            "First paragraph text.\n"
        );
        assert_eq!(
            &body[chunks[1].byte_start..chunks[1].byte_end],
            "Second paragraph text.\n"
        );
    }

    #[test]
    fn a_fence_of_long_unbroken_lines_stays_within_the_bound() {
        let mut body = String::from("```\n");
        for index in 0..10 {
            body.push_str(&format!("long-{}-{}\n", "x".repeat(1000), index));
        }
        body.push_str("```\n");
        let chunks = chunk_markdown(&body);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            assert!(chunk.text.len() <= MAX_CHUNK_BYTES);
        }
    }
}
