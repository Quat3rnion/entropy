use std::convert::TryFrom;
use std::io::{Error, ErrorKind, Read, Result};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// The longest chunk size line, with extensions, and the longest trailer part.
const MAX_LINE: usize = 1024;
const MAX_TRAILERS: usize = 8 * 1024;

/// Reads a chunked request body with fixed limits for the lines around the
/// data. Dropped before the end of the body, it discards the rest up to a
/// maximum; when the end was not found, it sets `incomplete`, and the
/// connection cannot be used again.
pub struct ChunkedReader<R: Read> {
    reader: R,
    state: State,
    /// Bytes of the lines around the data.
    overhead: usize,
    incomplete: Arc<AtomicBool>,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Size,
    Data(u64),
    End,
    Failed,
}

impl<R: Read> ChunkedReader<R> {
    pub fn new(reader: R, incomplete: Arc<AtomicBool>) -> Self {
        ChunkedReader {
            reader,
            state: State::Size,
            overhead: 0,
            incomplete,
        }
    }

    fn byte(&mut self) -> Result<u8> {
        let mut byte = [0];
        self.reader.read_exact(&mut byte)?;
        self.overhead += 1;
        Ok(byte[0])
    }

    /// One line without its CRLF. Takes its length from `allowed`.
    fn line(&mut self, allowed: &mut usize) -> Result<Vec<u8>> {
        let mut line = Vec::new();
        loop {
            match self.byte()? {
                b'\r' if self.byte()? == b'\n' => return Ok(line),
                b'\r' | b'\n' => return Err(malformed()),
                byte => line.push(byte),
            }
            *allowed = allowed.checked_sub(1).ok_or_else(malformed)?;
        }
    }

    fn next_chunk(&mut self) -> Result<State> {
        let mut allowed = MAX_LINE;
        let line = self.line(&mut allowed)?;
        let size = line.split(|byte| *byte == b';').next().unwrap_or(&[]);
        let end = size
            .iter()
            .rposition(|byte| !matches!(byte, b' ' | b'\t'))
            .map_or(0, |last| last + 1);
        let size = &size[..end];
        if size.is_empty() || size.len() > 15 || !size.iter().all(u8::is_ascii_hexdigit) {
            return Err(malformed());
        }
        let size = std::str::from_utf8(size)
            .ok()
            .and_then(|size| u64::from_str_radix(size, 16).ok())
            .ok_or_else(malformed)?;
        if size > 0 {
            return Ok(State::Data(size));
        }
        let mut allowed = MAX_TRAILERS;
        while !self.line(&mut allowed)?.is_empty() {}
        Ok(State::End)
    }

    fn advance(&mut self, buf: &mut [u8]) -> Result<usize> {
        loop {
            match self.state {
                State::Size => self.state = self.next_chunk()?,
                State::Data(0) => {
                    if !self.line(&mut 0)?.is_empty() {
                        return Err(malformed());
                    }
                    self.state = State::Size;
                }
                State::Data(left) => {
                    let len = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
                    let read = self.reader.read(&mut buf[..len])?;
                    if read == 0 {
                        return Err(ErrorKind::UnexpectedEof.into());
                    }
                    self.state = State::Data(left - read as u64);
                    return Ok(read);
                }
                State::End => return Ok(0),
                State::Failed => return Err(malformed()),
            }
        }
    }
}

fn malformed() -> Error {
    Error::new(ErrorKind::InvalidData, "Malformed chunked body")
}

impl<R: Read> Read for ChunkedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let result = self.advance(buf);
        if result.is_err() {
            self.state = State::Failed;
        }
        result
    }
}

impl<R: Read> Drop for ChunkedReader<R> {
    fn drop(&mut self) {
        let mut buf = [0; 8 * 1024];
        let mut discarded = 0;
        let start = std::time::Instant::now();
        self.overhead = 0;
        while self.state != State::End
            && discarded + self.overhead < super::MAX_DISCARD
            && start.elapsed() < super::MAX_DISCARD_TIME
        {
            match self.read(&mut buf) {
                Ok(read) => discarded += read,
                Err(_) => break,
            }
        }
        // The inner reader goes to the next request after this function.
        if self.state != State::End {
            self.incomplete.store(true, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ChunkedReader;
    use std::io::Read;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn read(mut body: &[u8]) -> (Option<String>, bool, String) {
        let incomplete = Arc::new(AtomicBool::new(false));
        let mut text = String::new();
        let ok = ChunkedReader::new(&mut body, incomplete.clone())
            .read_to_string(&mut text)
            .is_ok();
        let rest = String::from_utf8_lossy(body).into_owned();
        (ok.then(|| text), incomplete.load(Ordering::Acquire), rest)
    }

    #[test]
    fn reads_chunks_extensions_and_trailers_and_leaves_the_rest() {
        let body = b"3;name=x\r\nhel\r\nB \r\nlo world!!!\r\n0\r\nA: b\r\n\r\nGET /";
        assert_eq!(
            read(body),
            (Some("hello world!!!".into()), false, "GET /".into())
        );
    }

    #[test]
    fn a_malformed_or_cut_body_ends_the_connection() {
        let long = vec![b'1'; 5000];
        for body in [
            &b"x\r\n"[..],
            b"\r\n",
            b"+3\r\nhel\r\n0\r\n\r\n",
            b"3\nhel\r\n0\r\n\r\n",
            b"3\r\nhello\r\n0\r\n\r\n",
            b"3\r\nhe",
            b"10000000000000000\r\n",
            &long,
        ] {
            let (text, incomplete, _) = read(body);
            assert_eq!(text, None);
            assert!(incomplete);
        }
    }

    #[test]
    fn an_unread_body_is_discarded_to_its_end() {
        let mut body = &b"3\r\nhel\r\n0\r\n\r\nGET /"[..];
        let incomplete = Arc::new(AtomicBool::new(false));
        drop(ChunkedReader::new(&mut body, incomplete.clone()));
        assert!(!incomplete.load(Ordering::Acquire));
        assert_eq!(body, b"GET /");
    }
}
