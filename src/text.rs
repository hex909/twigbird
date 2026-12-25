//! Text in memory: a single copy, and where its lines start.

use std::hash::{DefaultHasher, Hasher};
use std::io::{self, Read, Write};
use std::ops::Range;

/// Text can grow by this much before it has to move to a bigger place.
const SPARE: usize = 64 * 1024;

/// A position between two characters. Lines are counted from 0, and `byte` is in the line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Place {
    pub line: usize,
    pub byte: usize,
}

pub struct Text {
    text: String,
    /// The byte every line starts at. There is always a first line.
    starts: Vec<u32>,
    /// The width of the widest line, see [`columns`].
    columns: usize,
}

impl Default for Text {
    fn default() -> Self {
        Self::new(String::new())
    }
}

impl Text {
    pub fn new(text: String) -> Self {
        let mut starts =
            Vec::with_capacity(memchr::memchr_iter(b'\n', text.as_bytes()).count() + 1);
        starts.push(0);
        starts.extend(line_starts(&text, 0));
        let columns = text.split('\n').map(columns).max().unwrap_or(0);
        Self {
            text,
            starts,
            columns,
        }
    }

    /// How many cells the widest line needs.
    pub fn columns(&self) -> usize {
        self.columns
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Text that ends with a line break has an empty line after it.
    pub fn line_count(&self) -> usize {
        self.starts.len()
    }

    /// Lines with something in them or a line break after them.
    pub fn written_lines(&self) -> usize {
        self.line_count() - usize::from(self.line(self.line_count() - 1).is_empty())
    }

    /// Where line `index` is, counted from 0 and without its line break.
    pub fn line_range(&self, index: usize) -> Range<usize> {
        let end = match self.starts.get(index + 1) {
            Some(next) => *next as usize - 1,
            None => self.text.len(),
        };
        self.starts[index] as usize..end
    }

    pub fn line(&self, index: usize) -> &str {
        &self.text[self.line_range(index)]
    }

    /// The line that `byte` is in. A line break belongs to the line it ends.
    pub fn line_at(&self, byte: usize) -> usize {
        self.starts
            .partition_point(|&start| start as usize <= byte)
            .saturating_sub(1)
    }

    pub fn place(&self, byte: usize) -> Place {
        let line = self.line_at(byte);
        Place {
            line,
            byte: byte - self.starts[line] as usize,
        }
    }

    pub fn byte(&self, place: Place) -> usize {
        self.starts[place.line] as usize + place.byte
    }

    /// The nearest place that this text has.
    pub fn nearest(&self, place: Place) -> Place {
        let line = place.line.min(self.line_count() - 1);
        let mut byte = place.byte.min(self.line(line).len());
        while !self.line(line).is_char_boundary(byte) {
            byte -= 1;
        }
        Place { line, byte }
    }

    pub fn replace(&mut self, range: Range<usize>, with: &str) {
        let first = self.line_at(range.start) + 1;
        let last = self.line_at(range.end) + 1;
        let widest =
            |text: &Self, end: usize| (first - 1..end).map(|i| columns(text.line(i))).max();
        let held_widest = widest(self, last) == Some(self.columns);
        let added = line_starts(with, range.start);
        self.starts.splice(first..last, added);
        let after = first + memchr::memchr_iter(b'\n', with.as_bytes()).count();
        for start in &mut self.starts[after..] {
            *start = (*start as usize - range.len() + with.len()) as u32;
        }

        let len = self.text.len() - range.len() + with.len();
        if len > self.text.capacity() {
            self.text.reserve_exact(len + SPARE - self.text.len());
        }
        self.text.replace_range(range, with);

        let widest = widest(self, after).unwrap_or(0);
        self.columns = if held_widest && widest < self.columns {
            self.text.split('\n').map(columns).max().unwrap_or(0)
        } else {
            self.columns.max(widest)
        };
    }

    /// The bytes this takes in memory.
    pub fn memory(&self) -> usize {
        self.text.capacity() + self.starts.capacity() * size_of::<u32>()
    }

    /// Writes the text with `\r\n` at the end of the lines if `crlf` is set.
    pub fn write_to(&self, mut to: impl Write, crlf: bool) -> io::Result<()> {
        if !crlf {
            return to.write_all(self.text.as_bytes());
        }
        for line in self.text.split_inclusive('\n') {
            match line.strip_suffix('\n') {
                Some(line) => {
                    to.write_all(line.as_bytes())?;
                    to.write_all(b"\r\n")?;
                }
                None => to.write_all(line.as_bytes())?,
            }
        }
        Ok(())
    }
}

/// How many cells of the code font a line needs, erring on the wide side.
fn columns(line: &str) -> usize {
    let bytes = line.bytes();
    if line.is_ascii() {
        return bytes.map(|b| if b == b'\t' { 4 } else { 1 }).sum();
    }
    let cells = |c| match c {
        '\t' => 4,
        c if c.is_ascii() => 1,
        _ => 2,
    };
    line.chars().map(cells).sum()
}

fn line_starts(text: &str, offset: usize) -> impl Iterator<Item = u32> + '_ {
    memchr::memchr_iter(b'\n', text.as_bytes()).map(move |at| (offset + at + 1) as u32)
}

/// Turns every `\r\n` into `\n`, in place.
pub fn without_cr(text: String) -> String {
    let mut bytes = text.into_bytes();
    let mut kept = 0;
    for i in 0..bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
            continue;
        }
        bytes[kept] = bytes[i];
        kept += 1;
    }
    bytes.truncate(kept);
    String::from_utf8(bytes).unwrap_or_else(|err| {
        // Can't happen: only whole characters were taken out.
        String::from_utf8_lossy(err.as_bytes()).into_owned()
    })
}

/// Stands for bytes that are not kept, to tell later whether others are the same.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    len: u64,
    hash: u64,
}

impl Fingerprint {
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn of(bytes: &[u8]) -> Self {
        let mut sum = Fingerprinter::default();
        sum.add(bytes);
        sum.finish()
    }

    /// Reads to the end, without keeping what it read.
    pub fn read(mut from: impl Read) -> io::Result<Self> {
        let mut sum = Fingerprinter::default();
        let mut part = vec![0; SPARE];
        loop {
            match from.read(&mut part) {
                Ok(0) => return Ok(sum.finish()),
                Ok(len) => sum.add(&part[..len]),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => return Err(err),
            }
        }
    }

    /// Whether `bytes` are the same. Bytes of another length are never looked at.
    pub fn is_of(&self, bytes: &[u8]) -> bool {
        self.len == bytes.len() as u64 && *self == Self::of(bytes)
    }
}

/// Works out a fingerprint from parts. How the bytes are cut up makes no difference.
#[derive(Default)]
pub struct Fingerprinter {
    len: u64,
    hasher: DefaultHasher,
}

impl Fingerprinter {
    pub fn add(&mut self, bytes: &[u8]) {
        self.len += bytes.len() as u64;
        self.hasher.write(bytes);
    }

    pub fn finish(&self) -> Fingerprint {
        Fingerprint {
            len: self.len,
            hash: self.hasher.finish(),
        }
    }
}

/// Passes everything on, and works out the fingerprint on the way.
pub struct Fingerprinting<W> {
    pub to: W,
    pub sum: Fingerprinter,
}

impl<W: Write> Write for Fingerprinting<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.to.write(bytes)?;
        self.sum.add(&bytes[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &Text) -> Vec<&str> {
        (0..text.line_count()).map(|i| text.line(i)).collect()
    }

    #[test]
    fn finds_lines() {
        let text = Text::new("one\ntwo\n\nfour".into());
        assert_eq!(lines(&text), ["one", "two", "", "four"]);
        assert_eq!(text.written_lines(), 4);
        for (byte, line) in [(0, 0), (3, 0), (4, 1), (8, 2), (9, 3), (13, 3)] {
            assert_eq!(text.line_at(byte), line, "byte {byte}");
        }

        assert_eq!(lines(&Text::default()), [""]);
        assert_eq!(Text::default().written_lines(), 0);
        assert_eq!(Text::new("a\n".into()).written_lines(), 1);
        assert_eq!(Text::new("\n\n".into()).written_lines(), 2);
    }

    #[test]
    fn keeps_the_lines_right_while_the_text_changes() {
        let mut text = Text::new("one\ntwo\nthree\n".into());
        // Every kind of change: in a line, over lines, at both ends, with and without breaks.
        for (range, with) in [
            (4..7, "2"),
            (3..4, ""),
            (0..0, "zero\n"),
            (2..9, "a\nb\n\nc"),
            (0..0, "\n"),
            (5..5, "ö\n"),
            (0..3, "x"),
        ] {
            text.replace(range, with);
            let fresh = Text::new(text.as_str().to_owned());
            assert_eq!(text.starts, fresh.starts, "{:?}", text.as_str());
            assert_eq!(text.columns, fresh.columns, "{:?}", text.as_str());
        }
        let end = text.len();
        text.replace(end..end, "last");
        text.replace(0..text.len(), "all\nnew");
        assert_eq!(lines(&text), ["all", "new"]);
        text.replace(0..text.len(), "");
        assert_eq!(lines(&text), [""]);
    }

    #[test]
    fn line_breaks_go_both_ways() {
        let windows = "one\r\ntwo\r\n\r\nlast\r";
        let text = Text::new(without_cr(windows.into()));
        assert_eq!(text.as_str(), "one\ntwo\n\nlast\r");
        let mut written = Vec::new();
        text.write_to(&mut written, true).unwrap();
        assert_eq!(written, windows.as_bytes());
        written.clear();
        text.write_to(&mut written, false).unwrap();
        assert_eq!(written, text.as_str().as_bytes());
    }

    #[test]
    fn fingerprints_tell_texts_apart() {
        let bytes: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let whole = Fingerprint::of(&bytes);
        assert!(whole.is_of(&bytes));
        assert_eq!(Fingerprint::read(&bytes[..]).unwrap(), whole);

        for size in [1, 3, 8, 1000, 65_537] {
            let mut parts = Fingerprinting {
                to: io::sink(),
                sum: Fingerprinter::default(),
            };
            for part in bytes.chunks(size) {
                parts.write_all(part).unwrap();
            }
            assert_eq!(parts.sum.finish(), whole, "in parts of {size}");
        }

        let mut other = bytes.clone();
        other[100_000] ^= 1;
        assert!(!whole.is_of(&other));
        assert!(!whole.is_of(&bytes[1..]));
        assert_ne!(Fingerprint::of(b""), Fingerprint::of(b"\0"));
    }
}
