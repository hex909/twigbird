//! Sets of characters, such as `[a-z_]`, `\w` or `\p{L}`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use regex_syntax::hir::{Class, HirKind};
use regex_syntax::ParserBuilder;

/// ASCII has its own table because almost all code is ASCII.
#[derive(Debug, PartialEq, Eq)]
pub struct Set {
    ascii: u128,
    /// Sorted, with gaps in between.
    others: Box<[(char, char)]>,
}

impl Set {
    pub fn contains(&self, c: char) -> bool {
        if c.is_ascii() {
            return self.has_ascii(c as u8);
        }
        let next = self.others.partition_point(|&(_, last)| last < c);
        self.others.get(next).is_some_and(|&(first, _)| first <= c)
    }

    pub fn has_ascii(&self, byte: u8) -> bool {
        self.ascii >> byte & 1 == 1
    }

    fn from_ranges(ranges: impl Iterator<Item = (char, char)>) -> Self {
        let mut ascii = 0;
        let mut others = Vec::new();
        for (first, last) in ranges {
            for byte in first as u32..=(last as u32).min(127) {
                ascii |= 1 << byte;
            }
            if !last.is_ascii() {
                others.push((first.max('\u{80}'), last));
            }
        }
        Self {
            ascii,
            others: others.into(),
        }
    }

    /// The bytes that characters of this set can start with.
    pub fn first_bytes(&self) -> Bytes {
        let mut bytes = Bytes([self.ascii, 0]);
        for &(first, last) in &self.others {
            for byte in first_byte(first)..=first_byte(last) {
                bytes.add(byte);
            }
        }
        bytes
    }
}

pub fn first_byte(c: char) -> u8 {
    c.encode_utf8(&mut [0; 4]).as_bytes()[0]
}

/// Reads one set the way the `regex` crate writes it. Equal sets share one copy: `\w` alone has
/// 700 ranges, and many patterns use it.
pub fn set(source: &str, ignore_case: bool) -> Option<Arc<Set>> {
    static KNOWN: OnceLock<Mutex<HashMap<(String, bool), Arc<Set>>>> = OnceLock::new();
    let key = (source.to_owned(), ignore_case);
    let mut known = KNOWN
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|broken| broken.into_inner());
    if let Some(set) = known.get(&key) {
        return Some(set.clone());
    }

    let tree = ParserBuilder::new()
        .case_insensitive(ignore_case)
        .build()
        .parse(source)
        .ok()?;
    let set = match tree.kind() {
        HirKind::Class(Class::Unicode(class)) => {
            Set::from_ranges(class.ranges().iter().map(|r| (r.start(), r.end())))
        }
        HirKind::Class(Class::Bytes(class)) => Set::from_ranges(
            class
                .ranges()
                .iter()
                .map(|r| (r.start() as char, r.end() as char)),
        ),
        // A set of one character.
        HirKind::Literal(text) => {
            let text = std::str::from_utf8(&text.0).ok()?;
            Set::from_ranges(text.chars().map(|c| (c, c)))
        }
        _ => return None,
    };
    let set = Arc::new(set);
    known.insert(key, set.clone());
    Some(set)
}

/// Whether a character belongs to a word, for `\b`.
pub fn is_word(c: char) -> bool {
    static WORD: OnceLock<Arc<Set>> = OnceLock::new();
    match c {
        'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => true,
        c if c.is_ascii() => false,
        c => WORD
            .get_or_init(|| set(r"\w", false).expect("a valid set"))
            .contains(c),
    }
}

/// A set of bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bytes([u128; 2]);

impl Bytes {
    pub const NONE: Self = Self([0; 2]);
    pub const ALL: Self = Self([u128::MAX; 2]);

    pub fn add(&mut self, byte: u8) {
        self.0[usize::from(byte >> 7)] |= 1 << (byte & 127);
    }

    pub fn without(mut self, byte: u8) -> Self {
        self.0[usize::from(byte >> 7)] &= !(1 << (byte & 127));
        self
    }

    pub fn add_all(&mut self, other: Self) {
        self.0[0] |= other.0[0];
        self.0[1] |= other.0[1];
    }

    pub fn contains(&self, byte: u8) -> bool {
        self.0[usize::from(byte >> 7)] >> (byte & 127) & 1 == 1
    }
}
