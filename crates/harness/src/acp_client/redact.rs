//! Keeps the values of an agent's declared environment names out of what a
//! turn records and streams.

use serde_json::Value;

/// Shorter values are common words and settings, not credentials.
const SHORTEST: usize = 8;
const MASK: &str = "[REDACTED]";

/// Values to mask, longest first.
pub(super) struct Secrets(Vec<String>);

impl Secrets {
    pub(super) fn new<'a>(values: impl Iterator<Item = &'a str>) -> Self {
        let mut all = Vec::new();
        for value in values {
            // A folder such as HOME is a setting. Its path is in most output.
            let path = std::path::Path::new(value);
            if path.is_absolute() && path.is_dir() {
                continue;
            }
            // A diff or a JSON document can carry a value in another shape.
            all.extend(value.lines().map(str::to_owned));
            all.push(value.to_owned());
            if let Ok(quoted) = serde_json::to_string(value) {
                all.push(quoted[1..quoted.len() - 1].to_owned());
            }
        }
        all.retain(|value| value.len() >= SHORTEST);
        all.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        all.dedup();
        Self(all)
    }

    pub(super) fn text(&self, raw: &str) -> String {
        self.0.iter().fold(raw.to_owned(), |text, secret| {
            text.replace(secret.as_str(), MASK)
        })
    }

    pub(super) fn value(&self, value: Value) -> Value {
        match value {
            Value::String(text) => Value::String(self.text(&text)),
            Value::Array(items) => items.into_iter().map(|item| self.value(item)).collect(),
            Value::Object(fields) => Value::Object(
                fields
                    .into_iter()
                    .map(|(key, value)| (self.text(&key), self.value(value)))
                    .collect(),
            ),
            other => other,
        }
    }

    /// The length of the start of `text` that cannot be part of a value which
    /// the next chunk completes.
    fn settled(&self, text: &str) -> usize {
        let open = text
            .char_indices()
            .map(|(at, _)| at)
            .find(|&at| {
                let tail = &text[at..];
                self.0
                    .iter()
                    .any(|secret| secret.len() > tail.len() && secret.starts_with(tail))
            })
            .unwrap_or(text.len());
        // Never cut a value that is already complete.
        self.0
            .iter()
            .flat_map(|secret| {
                text.match_indices(secret.as_str())
                    .map(|(start, found)| (start, start + found.len()))
            })
            .filter(|&(start, end)| start < open && end > open)
            .map(|(_, end)| end)
            .max()
            .unwrap_or(open)
    }
}

/// Text of one streamed message that waits for the next chunk.
#[derive(Default)]
pub(super) struct Held(String);

impl Held {
    /// Add a chunk and return what is safe to show now.
    pub(super) fn push(&mut self, secrets: &Secrets, chunk: &str) -> String {
        self.0.push_str(chunk);
        let settled = secrets.settled(&self.0);
        let rest = self.0.split_off(settled);
        secrets.text(&std::mem::replace(&mut self.0, rest))
    }

    /// The message ended: return the rest.
    pub(super) fn flush(&mut self, secrets: &Secrets) -> String {
        secrets.text(&std::mem::take(&mut self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(secrets: &[&str], chunks: &[&str]) -> Vec<String> {
        let secrets = Secrets::new(secrets.iter().copied());
        let mut held = Held::default();
        let mut shown: Vec<String> = chunks.iter().map(|c| held.push(&secrets, c)).collect();
        shown.push(held.flush(&secrets));
        shown
    }

    #[test]
    fn holds_only_a_possible_start_of_a_value() {
        assert_eq!(
            stream(&["s3cret-value"], &["a s3c", "ret-value b", " s3x"]),
            ["a ", "[REDACTED] b", " s3x", ""]
        );
        assert_eq!(stream(&[], &["a", "b"]), ["a", "b", ""]);
        assert_eq!(stream(&["", "short"], &["sho", "rt"]), ["sho", "rt", ""]);
    }

    #[test]
    fn masks_a_value_that_contains_another_or_repeats_its_start() {
        let both = stream(&["abcdefgh", "abcdefgh-more"], &["abcdefgh", "-more"]);
        assert_eq!(both.concat(), "[REDACTED]");
        let repeated = stream(&["abcdefgh-ab"], &["abcdefgh-ab", " end"]);
        assert_eq!(repeated.concat(), "[REDACTED] end");
        let lines = Secrets::new(["first-line\nsecond-line"].into_iter());
        assert_eq!(lines.text("+second-line"), "+[REDACTED]");
        let folder = std::env::temp_dir().display().to_string();
        assert_eq!(
            Secrets::new([folder.as_str()].into_iter()).text(&folder),
            folder
        );
    }
}
