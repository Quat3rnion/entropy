/// Fit whole UTF-8 scalars and their serialized header/footer in a model
/// result. Producing the body and continuation together avoids skipped text.
pub(crate) fn fit_text_page(
    text: &str,
    limit: usize,
    render: impl Fn(&str) -> String,
    model_size: impl Fn(&str) -> usize,
) -> Option<String> {
    let full = render(text);
    if model_size(&full) <= limit {
        return Some(full);
    }
    let mut lower = 0;
    let mut upper = text.len();
    while lower < upper {
        let mid = lower + (upper - lower).div_ceil(2);
        if model_size(&render(&text[..text.floor_char_boundary(mid)])) <= limit {
            lower = mid;
        } else {
            upper = mid - 1;
        }
    }
    let end = text.floor_char_boundary(lower);
    (end > 0).then(|| render(&text[..end]))
}
