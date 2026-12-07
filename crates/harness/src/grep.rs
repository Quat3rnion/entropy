//! Per-loop grep output, available only through the run's file tools.

use crate::subagents::Cancellation;
use crate::tools::{ToolContext, ToolError, ToolResult};
use regex_lite::Regex;
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;

mod redaction;
mod storage;
pub(crate) use storage::{artifact_name, cleanup_stale, Files, PREFIX};
use storage::{storage_error, TRUNCATED};

const PREVIEW_BYTES: usize = 48 * 1024;
const LINE_CHARS: usize = 480;
const LINE_LIMIT: usize = 16 * 1024 * 1024;
const COUNT_LIMIT: usize = 64 * 1024 * 1024;
const SHORT_PREVIEW: &str = "[grep preview truncated; read or grep the saved result]\n";
const INLINE: &str = "only the excerpt is kept";
const UNAVAILABLE: &str = "saved result unavailable; only the excerpt is kept";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Content,
    Files,
    Count,
}

struct Preview {
    text: String,
    records: usize,
    head: usize,
    limited: bool,
    clipped: bool,
    notes: String,
    reserved: usize,
}

impl Preview {
    fn wants(&mut self) -> bool {
        if self.records == self.head {
            self.limited = true;
        }
        !self.limited
    }

    fn push(&mut self, line: &str) {
        // Header and truncation notice also fit inside the output limit.
        if self.text.len() + self.reserved + line.len() > PREVIEW_BYTES - 4608 {
            self.limited = true;
        }
        if !self.limited {
            self.text.push_str(line);
        }
    }

    fn reserve_metadata(&mut self, path: &str) -> bool {
        let needed = serde_json::to_string(path).expect("JSON string").len() + 48;
        if self.text.len() + needed > PREVIEW_BYTES - 4608 {
            self.limited = true;
            return false;
        }
        self.reserved = needed;
        true
    }

    fn insert_metadata(&mut self, start: usize, count: usize, path: &str) {
        let path = serde_json::to_string(path).expect("JSON string");
        self.text
            .insert_str(start, &format!("[grep file: {count}; {path}]\n"));
        self.reserved = 0;
    }

    fn line(&mut self, path: &str, number: usize, text: &str, matched_at: Option<usize>) {
        let (snippet, clipped) = snippet(text, matched_at.unwrap_or(0));
        self.clipped |= clipped;
        self.row(path, number, &snippet, matched_at.is_some());
    }

    fn row(&mut self, path: &str, number: usize, snippet: &str, matched: bool) {
        let role = if matched { "match" } else { "context" };
        self.push(&format!("[grep row: {role}]\n{path}:{number}:{snippet}\n"));
    }
}

struct Saved<'a> {
    files: &'a Files,
    sink: Option<BufWriter<File>>,
    bytes: usize,
    truncated: bool,
    unavailable: bool,
}

impl Saved<'_> {
    fn record(&mut self, pieces: &[&[u8]]) -> Result<(), ToolError> {
        if let Some(sink) = self.sink.as_mut().filter(|_| !self.truncated) {
            match self.files.write_record(sink, &mut self.bytes, pieces) {
                Ok(written) => self.truncated = !written,
                Err(_) => {
                    self.unavailable = true;
                    self.sink = None;
                }
            }
        }
        Ok(())
    }
}

fn check_cancel(cancellation: Option<&Cancellation>) -> Result<(), ToolError> {
    if let Some(reason) = cancellation.and_then(Cancellation::reason) {
        return Err(ToolError::Interrupted(reason));
    }
    Ok(())
}

// Consume the whole line, but never buffer more than LINE_LIMIT plus
// its possible LF/CRLF. Line search and whole-file count remain exact
// within the documented limits.
fn bounded_line(
    reader: &mut impl BufRead,
    out: &mut Vec<u8>,
    cancel: Option<&Cancellation>,
) -> Result<usize, ToolError> {
    out.clear();
    let mut total = 0;
    loop {
        check_cancel(cancel)?;
        let buf = reader.fill_buf().map_err(storage_error)?;
        if buf.is_empty() {
            return Ok(total);
        }
        let newline = buf.iter().position(|&b| b == b'\n');
        let len = newline.map_or(buf.len(), |index| index + 1);
        let keep = len.min((LINE_LIMIT + 2).saturating_sub(out.len()));
        out.extend_from_slice(&buf[..keep]);
        reader.consume(len);
        total += len;
        if newline.is_some() {
            return Ok(total);
        }
    }
}

fn report_omission(
    preview: &mut Preview,
    saved: &mut Saved<'_>,
    omitted: &mut usize,
    text: String,
) -> Result<(), ToolError> {
    *omitted += 1;
    saved.record(&[text.as_bytes()])?;
    if preview.notes.len() + text.len() <= 4096 {
        preview.notes.push_str(&text);
    }
    Ok(())
}

pub(crate) fn search(
    args: &Value,
    ctx: &ToolContext<'_>,
    files: &Files,
    cancellation: Option<&Cancellation>,
    save: bool,
    mut touched: Option<&mut std::collections::BTreeSet<PathBuf>>,
    candidates: impl FnOnce() -> Vec<PathBuf>,
) -> Result<ToolResult, ToolError> {
    let pattern = args["pattern"]
        .as_str()
        .ok_or_else(|| ToolError::BadArguments("missing or invalid pattern".into()))?;
    let mode = match args["mode"].as_str() {
        Some("files_with_matches") => Mode::Files,
        Some("count") => Mode::Count,
        _ => Mode::Content,
    };
    let filter = args["glob"].as_str().unwrap_or("").trim();
    let case_sensitive = args["case_sensitive"].as_bool().unwrap_or(true);
    let context = args["context"].as_u64().unwrap_or(0).min(10) as usize;
    let head = args["head_limit"].as_u64().unwrap_or(200).clamp(1, 2000) as usize;
    let pattern = if case_sensitive {
        pattern.to_owned()
    } else {
        pattern.to_lowercase()
    };
    let regex = Regex::new(&pattern)
        .map_err(|err| ToolError::BadArguments(format!("invalid pattern: {err}")))?;
    let sources: Box<dyn Iterator<Item = (String, Option<PathBuf>, File)>> =
        if filter.starts_with(PREFIX) {
            Box::new(std::iter::once((
                filter.to_owned(),
                None,
                files.open(filter, &ctx.root)?,
            )))
        } else {
            // Compile the filter once, not per candidate.
            let glob = if filter.is_empty() {
                None
            } else {
                Some(
                    crate::glob_pattern::GlobPattern::new(filter).map_err(|err| {
                        ToolError::BadArguments(format!("{err} {}", crate::glob_pattern::SYNTAX))
                    })?,
                )
            };
            Box::new(candidates().into_iter().filter_map(move |path| {
                let relative = path.strip_prefix(&ctx.root).ok()?.to_string_lossy();
                if glob.as_ref().is_some_and(|glob| !glob.matches(&relative)) {
                    return None;
                }
                let file = File::open(&path).ok()?;
                Some((relative.into_owned(), Some(path), file))
            }))
        };
    let (mut uri, sink, unavailable_reason) = if save {
        match files.create(ctx) {
            Ok((uri, file)) => (Some(uri), Some(BufWriter::new(file)), None),
            Err(error) => (None, None, Some(error.to_string())),
        }
    } else {
        (None, None, None)
    };
    let mut saved = Saved {
        files,
        sink,
        bytes: 0,
        truncated: false,
        unavailable: false,
    };
    let mut preview = Preview {
        text: String::new(),
        records: 0,
        head,
        limited: false,
        clipped: false,
        notes: String::new(),
        reserved: 0,
    };
    let (mut total, mut matching_files, mut omitted) = (0usize, 0usize, 0usize);
    let mut raw = Vec::new();
    for (relative, source, mut file) in sources {
        check_cancel(cancellation)?;
        let is_saved_result = source.is_none();
        let preview_start = preview.text.len();
        if mode == Mode::Count {
            let len = file.metadata().map_err(storage_error)?.len();
            if len <= COUNT_LIMIT as u64 {
                raw.clear();
                Read::by_ref(&mut file)
                    .take(COUNT_LIMIT as u64 + 1)
                    .read_to_end(&mut raw)
                    .map_err(storage_error)?;
            }
            if len > COUNT_LIMIT as u64 || raw.len() > COUNT_LIMIT {
                let len = len.max(raw.len() as u64);
                report_omission(&mut preview, &mut saved, &mut omitted, format!(
                    "[not searched: {relative}, {len} bytes over the {COUNT_LIMIT} byte limit; read it with read byte_offset]\n"
                ))?;
                continue;
            }
            let Ok(text) = std::str::from_utf8(&raw) else {
                continue;
            };
            let count = if case_sensitive {
                regex.find_iter(text).count()
            } else {
                regex.find_iter(&text.to_lowercase()).count()
            };
            if count != 0 {
                total += count;
                matching_files += 1;
                let row = format!("{relative}:{count}\n");
                saved.record(&[row.as_bytes()])?;
                if preview.wants() {
                    preview.records += 1;
                    preview.push(&row);
                    if let (Some(touched), Some(source)) = (touched.as_deref_mut(), source) {
                        touched.insert(source);
                    }
                }
            }
            continue;
        }
        let mut reader = BufReader::new(file);
        let (mut line_number, mut file_matches, mut after_until, mut last_shown) =
            (0usize, 0, 0, 0);
        let mut before: VecDeque<(usize, String, bool)> = VecDeque::new();
        let mut redactor = redaction::Redactor::for_path(&relative);
        loop {
            let len = bounded_line(&mut reader, &mut raw, cancellation)?;
            if len == 0 {
                break;
            }
            line_number += 1;
            let suffix_len = if len != raw.len() {
                0
            } else if raw.ends_with(b"\r\n") {
                2
            } else {
                usize::from(raw.ends_with(b"\n"))
            };
            if len - suffix_len > LINE_LIMIT {
                // Scan the buffered prefix for a multiline introducer, but
                // do not expose or match the omitted source line.
                let prefix = std::str::from_utf8(&raw).unwrap_or_else(|err| {
                    std::str::from_utf8(&raw[..err.valid_up_to()]).expect("valid prefix")
                });
                if !is_saved_result {
                    let _ = redactor.line(prefix, 0);
                }
                report_omission(&mut preview, &mut saved, &mut omitted, format!(
                    "[not searched: {relative} line {line_number}, {len} bytes over the {LINE_LIMIT} byte limit; read it with read byte_offset]\n"
                ))?;
                continue;
            }
            let Ok(raw_line) = std::str::from_utf8(&raw) else {
                continue;
            };
            if raw_line.contains('\0') {
                continue;
            }
            let line = raw_line
                .strip_suffix('\n')
                .map_or(raw_line, |line| line.strip_suffix('\r').unwrap_or(line));
            let folded;
            let haystack = if case_sensitive {
                line
            } else {
                folded = line.to_lowercase();
                folded.as_str()
            };
            let matched = regex.find(haystack);
            let index = matched.as_ref().map_or(0, |found| {
                if case_sensitive {
                    found.start()
                } else {
                    original_offset(line, found.start())
                }
            });
            let (redacted, index) = if is_saved_result {
                (std::borrow::Cow::Borrowed(line), index)
            } else {
                redactor.line(line, index)
            };
            if matched.is_some() {
                file_matches += 1;
                let prefix = format!("{relative}:{line_number}:");
                let suffix = if raw.ends_with(b"\r\n") {
                    b"\r\n".as_slice()
                } else {
                    b"\n".as_slice()
                };
                saved.record(&[prefix.as_bytes(), redacted.as_bytes(), suffix])?;
                if preview.wants() {
                    preview.records += 1;
                    if mode == Mode::Files {
                        preview.push(&format!("{relative}\n"));
                    } else {
                        if context > 0
                            && last_shown != 0
                            && last_shown + 1 < line_number.saturating_sub(context)
                        {
                            preview.push("--\n");
                        }
                        if last_shown == 0 && !preview.reserve_metadata(&relative) {
                            continue;
                        }
                        for (n, row, clipped) in before.drain(..).filter(|(n, ..)| *n > last_shown)
                        {
                            preview.row(&relative, n, &row, false);
                            preview.clipped |= clipped;
                        }
                        preview.line(&relative, line_number, &redacted, Some(index));
                        after_until = line_number + context;
                        last_shown = line_number;
                    }
                }
            } else if !preview.limited && mode == Mode::Content && context > 0 {
                if line_number <= after_until {
                    preview.line(&relative, line_number, &redacted, None);
                    last_shown = line_number;
                } else {
                    let (row, clipped) = snippet(&redacted, 0);
                    if before.len() == context {
                        before.pop_front();
                    }
                    before.push_back((line_number, row, clipped));
                }
            }
        }
        if file_matches > 0 {
            total += file_matches;
            matching_files += 1;
            if let (Some(touched), Some(source)) = (touched.as_deref_mut(), source) {
                // Only displayed results can load nested repository guidance.
                if last_shown > 0
                    || (mode == Mode::Files && !preview.limited)
                    || (mode == Mode::Count && !preview.limited && preview.records < preview.head)
                {
                    touched.insert(source);
                }
            }
            if mode == Mode::Content && preview.text.len() > preview_start {
                preview.insert_metadata(preview_start, file_matches, &relative);
            }
        }
    }
    if total == 0 && omitted == 0 {
        if let Some(sink) = saved.sink.take() {
            drop(sink);
            saved.files.release_footer();
        }
        if let Some(uri) = uri {
            files.discard(&uri).map_err(storage_error)?;
        }
        return Ok(ToolResult {
            output: "[grep results: 0 matches in 0 files; 0 bytes; no matches]\n".into(),
            log_handle: None,
            revision: None,
        });
    }
    if let Some(mut sink) = saved.sink.take() {
        let completion = if saved.truncated {
            sink.write_all(TRUNCATED.as_bytes())
                .map(|_| saved.bytes += TRUNCATED.len())
        } else {
            saved.files.release_footer();
            Ok(())
        };
        if completion.and_then(|()| sink.flush()).is_err() {
            saved.unavailable = true;
        }
    }
    if saved.unavailable {
        saved.bytes = 0;
        uri = None;
    }
    let notice = if preview.limited || preview.clipped {
        if uri.is_some() {
            SHORT_PREVIEW
        } else {
            "[grep preview truncated; narrow the search]\n"
        }
    } else {
        ""
    };
    let quota = if saved.truncated { TRUNCATED } else { "" };
    let incomplete = if omitted > 0 {
        format!("[grep search incomplete: {omitted} lines or files not searched]\n")
    } else {
        String::new()
    };
    let path = uri
        .as_deref()
        .unwrap_or(if save { UNAVAILABLE } else { INLINE });
    let reason = unavailable_reason.map_or_else(
        || {
            if saved.unavailable {
                "[grep result unavailable: could not write the temporary file]\n".to_owned()
            } else {
                String::new()
            }
        },
        |reason| format!("[grep result unavailable: {reason}]\n"),
    );
    Ok(ToolResult {
        output: format!("[grep results: {total} matches in {matching_files} files; {} bytes; {path}]\n{notice}{quota}{incomplete}{}{}{reason}", saved.bytes, preview.text, preview.notes),
        log_handle: uri,
        revision: None,
    })
}

fn original_offset(line: &str, offset: usize) -> usize {
    if line.is_ascii() {
        return offset;
    }
    let mut consumed = 0;
    for (i, ch) in line.char_indices() {
        consumed += ch.to_lowercase().map(char::len_utf8).sum::<usize>();
        if consumed > offset {
            return i;
        }
    }
    line.len()
}

fn snippet(line: &str, offset: usize) -> (String, bool) {
    let content = line.trim();
    if content.char_indices().nth(LINE_CHARS).is_none() {
        return (content.to_owned(), false);
    }
    let offset = offset
        .saturating_sub(line.len() - line.trim_start().len())
        .min(content.len());
    let start = content[..offset]
        .char_indices()
        .rev()
        .nth(LINE_CHARS / 2 - 1)
        .map_or(0, |(i, _)| i);
    let end = content[start..]
        .char_indices()
        .nth(LINE_CHARS)
        .map_or(content.len(), |(i, _)| start + i);
    let prefix = if start == 0 { "" } else { "..." };
    (
        format!(
            "{prefix}{} [line truncated: {} chars]",
            &content[start..end],
            line.chars().count()
        ),
        true,
    )
}
