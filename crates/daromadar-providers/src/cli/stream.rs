//! Stream framing (spec 05 §4.5): stdout and stderr are read as bytes and split on `\n`; a line is handed on only when
//! it is complete, so a multi-byte UTF-8 character split across two reads is reassembled.
//!
//! [`Framer`] holds the incomplete tail between reads. A stdout line longer than [`MAX_LINE`] (16 MiB) is a
//! `ProtocolError`; [`NonJsonCounter`] counts the lines that do not parse as JSON, and more than
//! [`MAX_NON_JSON_LINES`] is a `ProtocolError` as well. Unknown discriminators are the adapter's to count (§4.5).

/// The longest stdout line accepted, without its `\n` (16 MiB).
pub const MAX_LINE: usize = 16 * 1024 * 1024;

/// More non-JSON stdout lines than this end the turn with `ProtocolError`.
pub const MAX_NON_JSON_LINES: u32 = 100;

/// A line grew past the framer's limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("stream line longer than {max} bytes")]
pub struct LineTooLong {
    /// The limit.
    pub max: usize,
}

/// Splits a byte stream into complete lines.
#[derive(Debug)]
pub struct Framer {
    buf: Vec<u8>,
    max: usize,
    /// After an overlong line in lossy mode: drop bytes up to the next `\n`.
    skipping: bool,
}

impl Framer {
    /// A framer for lines of at most `max` bytes ([`MAX_LINE`] for stdout).
    pub fn new(max: usize) -> Framer {
        Framer {
            buf: Vec::new(),
            max,
            skipping: false,
        }
    }

    /// Adds `chunk` and returns the lines it completed, without their `\n` and a trailing `\r`. Empty lines are
    /// skipped. A line longer than the limit is an error; the framer must not be used after it.
    pub fn push(&mut self, chunk: &[u8]) -> Result<Vec<Vec<u8>>, LineTooLong> {
        let mut lines = Vec::new();
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            let complete = part.last() == Some(&b'\n');
            let body = if complete {
                &part[..part.len() - 1]
            } else {
                part
            };
            if self.buf.len() + body.len() > self.max {
                return Err(LineTooLong { max: self.max });
            }
            self.buf.extend_from_slice(body);
            if complete {
                let mut line = std::mem::take(&mut self.buf);
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if !line.is_empty() {
                    lines.push(line);
                }
            }
        }
        Ok(lines)
    }

    /// Like [`Framer::push`], but an overlong line is cut at the limit and the rest of it dropped (stderr, whose
    /// lines only feed the classifier).
    pub fn push_lossy(&mut self, chunk: &[u8]) -> Vec<Vec<u8>> {
        let mut lines = Vec::new();
        for part in chunk.split_inclusive(|b| *b == b'\n') {
            let complete = part.last() == Some(&b'\n');
            if self.skipping {
                self.skipping = !complete;
                continue;
            }
            let body = if complete {
                &part[..part.len() - 1]
            } else {
                part
            };
            let room = self.max - self.buf.len();
            if body.len() > room {
                self.buf.extend_from_slice(&body[..room]);
                lines.push(std::mem::take(&mut self.buf));
                self.skipping = !complete;
                continue;
            }
            self.buf.extend_from_slice(body);
            if complete {
                let line = std::mem::take(&mut self.buf);
                if !line.is_empty() {
                    lines.push(line);
                }
            }
        }
        lines
    }

    /// The bytes after the last `\n` at EOF, if any: an incomplete last line.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        let rest = std::mem::take(&mut self.buf);
        (!rest.is_empty() && !self.skipping).then_some(rest)
    }
}

/// One complete stdout line, as the machinery hands it to the provider adapter.
#[derive(Debug)]
pub enum StdoutLine<'a> {
    /// A line that parsed as JSON, with its raw bytes.
    Json {
        /// The parsed value.
        value: &'a serde_json::Value,
        /// The raw line.
        raw: &'a [u8],
    },
    /// A line that is not JSON (counted, §4.5).
    NonJson {
        /// The raw line.
        raw: &'a [u8],
    },
}

/// Counts non-JSON stdout lines (§4.5).
#[derive(Clone, Copy, Debug, Default)]
pub struct NonJsonCounter {
    count: u32,
}

impl NonJsonCounter {
    /// Counts one more non-JSON line; `true` once the count is above [`MAX_NON_JSON_LINES`].
    pub fn bump(&mut self) -> bool {
        self.count = self.count.saturating_add(1);
        self.count > MAX_NON_JSON_LINES
    }

    /// The lines counted so far.
    pub fn count(&self) -> u32 {
        self.count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &[u8] = "{\"a\":\"Grüße 🎉\"}\r\n\n{\"b\":2}\n{\"c\"".as_bytes();

    fn all_at_once() -> Vec<Vec<u8>> {
        Framer::new(MAX_LINE).push(TEXT).unwrap()
    }

    #[test]
    fn lines_are_complete_and_trimmed() {
        let lines = all_at_once();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "{\"a\":\"Grüße 🎉\"}".as_bytes());
        assert_eq!(lines[1], b"{\"b\":2}");
        let mut f = Framer::new(MAX_LINE);
        f.push(TEXT).unwrap();
        assert_eq!(f.finish().as_deref(), Some(&b"{\"c\""[..]));
        assert_eq!(f.finish(), None);
    }

    #[test]
    fn every_split_point_gives_the_same_lines() {
        let expected = all_at_once();
        for cut in 0..=TEXT.len() {
            let mut f = Framer::new(MAX_LINE);
            let mut got = f.push(&TEXT[..cut]).unwrap();
            got.extend(f.push(&TEXT[cut..]).unwrap());
            assert_eq!(got, expected, "cut at {cut}");
        }
    }

    #[test]
    fn overlong_line_is_an_error_also_across_reads() {
        let mut f = Framer::new(8);
        assert_eq!(f.push(b"12345678\n").unwrap(), [b"12345678".to_vec()]);
        f.push(b"12345").unwrap();
        assert_eq!(f.push(b"6789"), Err(LineTooLong { max: 8 }));
        assert_eq!(
            LineTooLong { max: 8 }.to_string(),
            "stream line longer than 8 bytes"
        );
    }

    #[test]
    fn lossy_mode_cuts_and_skips_the_rest() {
        let mut f = Framer::new(4);
        let lines = f.push_lossy(b"abcdefgh\nxy\nlong-");
        assert_eq!(lines, [b"abcd".to_vec(), b"xy".to_vec(), b"long".to_vec()]);
        assert_eq!(f.push_lossy(b"er\nok\n"), [b"ok".to_vec()]);
        assert_eq!(f.push_lossy(b"\n"), Vec::<Vec<u8>>::new());
        let mut g = Framer::new(4);
        assert_eq!(g.push_lossy(b"abcdefg"), [b"abcd".to_vec()]);
        assert_eq!(g.finish(), None);
    }

    #[test]
    fn non_json_counter_trips_above_one_hundred() {
        let mut c = NonJsonCounter::default();
        for _ in 0..MAX_NON_JSON_LINES {
            assert!(!c.bump());
        }
        assert!(c.bump());
        assert_eq!(c.count(), 101);
    }
}
