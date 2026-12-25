//! A small stand-in for the `fancy-regex` crate, with only the parts `syntect` uses.
//!
//! The real crate builds lookup tables for every pattern it runs. Coloring one language uses
//! hundreds of patterns, so its tables take 10 to 25 MB for each language and almost 100 MB for
//! PHP. This one follows the pattern step by step while it reads the text, like Oniguruma, the
//! engine these language definitions were written for. A pattern takes a few hundred bytes.
//!
//! It accepts the same patterns and finds the same matches. `Cargo.toml` of Twigbird puts it in
//! the place of the real crate.

mod class;
mod find;
mod parse;
mod program;

use std::fmt;

/// Why a pattern can't be used, or why a search was given up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The pattern is wrong at this byte.
    Pattern(usize, &'static str),
    /// The text needs too many attempts.
    TooManySteps,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Pattern(at, reason) => write!(f, "pattern error at byte {at}: {reason}"),
            Error::TooManySteps => write!(f, "the search took too many steps"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub struct RegexBuilder {
    pattern: String,
}

impl RegexBuilder {
    pub fn new(pattern: &str) -> Self {
        Self {
            pattern: pattern.to_owned(),
        }
    }

    /// Patterns are always read the Oniguruma way here.
    pub fn oniguruma_mode(&mut self, _yes: bool) -> &mut Self {
        self
    }

    pub fn build(&self) -> Result<Regex> {
        Regex::new(&self.pattern)
    }
}

#[derive(Debug)]
pub struct Regex {
    program: program::Program,
}

impl Regex {
    pub fn new(pattern: &str) -> Result<Self> {
        let pattern = parse::parse(pattern)?;
        let program = program::Program::new(&pattern).map_err(|why| Error::Pattern(0, why))?;
        Ok(Self { program })
    }

    pub fn is_match(&self, text: &str) -> Result<bool> {
        Ok(find::find(&self.program, text, 0)?.is_some())
    }

    /// The first match that starts at `pos` or later. What comes before `pos` still counts for
    /// `^`, `\b` and look-behinds.
    pub fn captures_from_pos(&self, text: &str, pos: usize) -> Result<Option<Captures>> {
        Ok(find::find(&self.program, text, pos)?.map(|groups| Captures { groups }))
    }
}

/// Where a match and its groups are. Group 0 is the whole match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captures {
    groups: Vec<Option<Match>>,
}

impl Captures {
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.groups.len()
    }

    pub fn get(&self, group: usize) -> Option<Match> {
        self.groups.get(group).copied().flatten()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Match {
    start: usize,
    end: usize,
}

impl Match {
    pub fn start(&self) -> usize {
        self.start
    }

    pub fn end(&self) -> usize {
        self.end
    }
}

#[cfg(test)]
mod tests;
