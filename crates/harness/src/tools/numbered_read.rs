/// Shorten an existing numbered read at a complete row. The producer's
/// footer uses zero-based offsets, while row numbers are one-based.
pub(crate) fn repage_numbered_read(output: &str, limit: usize) -> Option<String> {
    let (rows, footer) = output.strip_suffix('\n')?.rsplit_once('\n')?;
    let (range, suffix) = footer.strip_prefix('[')?.split_once(" lines] ")?;
    let (span, total) = range.split_once(" of ")?;
    let (start, end) = span.split_once('-')?;
    let (start, end, total) = (
        start.parse::<usize>().ok()?,
        end.parse::<usize>().ok()?,
        total.parse::<usize>().ok()?,
    );
    if !(start < end && end <= total && end - start <= 2000) {
        return None;
    }
    if (end == total && suffix != "(end of file)")
        || (end < total
            && suffix
                .strip_prefix("continue with offset ")?
                .parse::<usize>()
                .ok()?
                != end)
    {
        return None;
    }
    let mut length = 0;
    let mut keep = None;
    let mut count = 0;
    for row in rows.split_inclusive('\n') {
        count += 1;
        let (number, _) = row.split_once('\t')?;
        let number = number.trim_start().parse::<usize>().ok()?;
        if start.checked_add(count)? != number {
            return None;
        }
        length += row.len();
        let marker = format!("[{start}-{number} of {total} lines] continue with offset {number}\n");
        let newline = !row.ends_with('\n');
        if length + usize::from(newline) + marker.len() <= limit {
            keep = Some((length, newline, marker));
        }
    }
    if count != end - start {
        return None;
    }
    if let Some((length, newline, marker)) = keep {
        let newline = if newline { "\n" } else { "" };
        return Some(format!("{}{newline}{marker}", &rows[..length]));
    }
    let marker = format!(
        "[read lines omitted; continue with offset {start}. For a long line, request a byte page.]"
    );
    Some(if limit >= marker.len() {
        marker
    } else {
        "[cut]"[..limit.min(5)].to_owned()
    })
}
