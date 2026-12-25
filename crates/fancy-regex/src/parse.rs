//! Reads a pattern into a tree.

use std::sync::Arc;

use crate::class::{self, Set};
use crate::{Error, Result};

/// Deeper nesting than this is refused, so a pattern can't overflow the stack.
const MAX_DEPTH: usize = 64;
/// A part with a higher count than this is refused, because each time is written out.
const MAX_COUNT: u32 = 1000;

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Empty,
    /// Text to find as it is. With `ignore_case` it is ASCII in lower case.
    Text {
        text: String,
        ignore_case: bool,
    },
    Set(Arc<Set>),
    /// `.`
    Any {
        newline: bool,
    },
    Sequence(Vec<Node>),
    /// The first one that leads to a match wins.
    Either(Vec<Node>),
    Group(usize, Box<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        /// `u32::MAX` is as often as possible.
        max: u32,
        lazy: bool,
    },
    /// Once matched, no other way through it is tried.
    Atomic(Box<Node>),
    Look {
        node: Box<Node>,
        behind: bool,
        negative: bool,
    },
    Place(Place),
    /// The text an earlier group matched.
    Same {
        group: usize,
        ignore_case: bool,
    },
}

/// Conditions on a position that take no text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    TextStart,
    TextEnd,
    LineStart,
    LineEnd,
    WordEdge,
    NotWordEdge,
}

#[derive(Debug, PartialEq)]
pub struct Pattern {
    pub node: Node,
    /// Without the whole match.
    pub groups: usize,
}

pub fn parse(source: &str) -> Result<Pattern> {
    let mut parser = Parser {
        source,
        at: 0,
        depth: 0,
        groups: 0,
        flags: Flags::default(),
    };
    let node = parser.either()?;
    if parser.at < source.len() {
        return Err(parser.error("this doesn't belong here"));
    }
    if highest_same(&node) > parser.groups {
        return Err(parser.error("there is no such group"));
    }
    Ok(Pattern {
        node,
        groups: parser.groups,
    })
}

fn highest_same(node: &Node) -> usize {
    match node {
        Node::Same { group, .. } => *group,
        Node::Sequence(nodes) | Node::Either(nodes) => {
            nodes.iter().map(highest_same).max().unwrap_or(0)
        }
        Node::Group(_, node)
        | Node::Repeat { node, .. }
        | Node::Atomic(node)
        | Node::Look { node, .. } => highest_same(node),
        _ => 0,
    }
}

#[derive(Clone, Copy, Default)]
struct Flags {
    ignore_case: bool,
    multi_line: bool,
    dot_newline: bool,
    swap_greed: bool,
    /// Spaces and comments in the pattern don't count.
    spaced: bool,
}

struct Parser<'a> {
    source: &'a str,
    at: usize,
    depth: usize,
    groups: usize,
    flags: Flags,
}

/// What a backslash can stand for.
enum Escape {
    Char(char),
    /// A set, in the way the `regex` crate writes it.
    Set(String),
    Node(Node),
}

impl Parser<'_> {
    fn error(&self, reason: &'static str) -> Error {
        Error::Pattern(self.at, reason)
    }

    fn rest(&self) -> &str {
        &self.source[self.at..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += c.len_utf8();
        Some(c)
    }

    /// Steps over `text` if it comes next.
    fn take(&mut self, text: &str) -> bool {
        let found = self.rest().starts_with(text);
        if found {
            self.at += text.len();
        }
        found
    }

    fn skip_space(&mut self) -> Result<()> {
        loop {
            match self.peek() {
                Some('#') if self.flags.spaced => {
                    self.at += self
                        .rest()
                        .find('\n')
                        .map_or(self.rest().len(), |end| end + 1);
                }
                Some(' ' | '\r' | '\n' | '\t') if self.flags.spaced => self.at += 1,
                Some('(') if self.rest().starts_with("(?#") => loop {
                    match self.next() {
                        Some(')') => break,
                        Some('\\') => {
                            self.next();
                        }
                        Some(_) => {}
                        None => return Err(self.error("the comment has no end")),
                    }
                },
                _ => return Ok(()),
            }
        }
    }

    fn either(&mut self) -> Result<Node> {
        let first = self.sequence()?;
        self.skip_space()?;
        if self.peek() != Some('|') {
            return Ok(first);
        }
        let mut choices = Vec::new();
        let mut add = |node| match node {
            Node::Either(nodes) => choices.extend(nodes),
            node => choices.push(node),
        };
        add(first);
        while self.take("|") {
            add(self.sequence()?);
            self.skip_space()?;
        }
        Ok(Node::Either(choices))
    }

    fn sequence(&mut self) -> Result<Node> {
        let mut nodes = Vec::new();
        while self.at < self.source.len() {
            let before = self.at;
            let node = self.piece()?;
            if self.at == before {
                break;
            }
            match node {
                Node::Empty => {}
                Node::Sequence(more) => more.into_iter().for_each(|node| push(&mut nodes, node)),
                node => push(&mut nodes, node),
            }
        }
        Ok(match nodes.len() {
            0 => Node::Empty,
            1 => nodes.remove(0),
            _ => Node::Sequence(nodes),
        })
    }

    /// One part of a sequence with its `?`, `*`, `+` or `{2,3}`.
    fn piece(&mut self) -> Result<Node> {
        let node = self.atom()?;
        self.skip_space()?;
        let (min, max, end) = match self.peek() {
            Some('?') => (0, 1, self.at + 1),
            Some('*') => (0, u32::MAX, self.at + 1),
            Some('+') => (1, u32::MAX, self.at + 1),
            Some('{') => match self.braces() {
                Some(count) => count,
                // Anything else in braces is just text.
                None => return Ok(node),
            },
            _ => return Ok(node),
        };
        if matches!(node, Node::Empty | Node::Place(_) | Node::Look { .. }) {
            return Err(self.error("there is nothing to repeat"));
        }
        if min > MAX_COUNT || max < min || max > MAX_COUNT && max != u32::MAX {
            return Err(self.error("this count can't be used"));
        }
        self.at = end;
        self.skip_space()?;
        let lazy = self.take("?") != self.flags.swap_greed;
        let node = Node::Repeat {
            node: Box::new(node),
            min,
            max,
            lazy,
        };
        Ok(match self.take("+") {
            true => Node::Atomic(Box::new(node)),
            false => node,
        })
    }

    /// `{2}`, `{2,}`, `{,3}` or `{2,3}`, and where it ends.
    fn braces(&self) -> Option<(u32, u32, usize)> {
        let inside = self.rest().strip_prefix('{')?;
        let inside = &inside[..inside.find('}')?];
        let number = |text: &str, missing| {
            let text = if self.flags.spaced { text.trim() } else { text };
            match text.is_empty() {
                true => missing,
                false if text.bytes().all(|b| b.is_ascii_digit()) => text.parse().ok(),
                false => None,
            }
        };
        let (min, max) = match inside.split_once(',') {
            Some((min, max)) => (number(min, Some(0))?, number(max, Some(u32::MAX))?),
            None => {
                let count = number(inside, None)?;
                (count, count)
            }
        };
        Some((min, max, self.at + inside.len() + 2))
    }

    fn atom(&mut self) -> Result<Node> {
        self.skip_space()?;
        let multi_line = self.flags.multi_line;
        let node = match self.peek() {
            None | Some('+' | '*' | '?' | '|' | ')') => return Ok(Node::Empty),
            Some('(') => return self.group(),
            Some('[') => return self.class(),
            Some('\\') => {
                return match self.escape(false)? {
                    Escape::Char(c) => self.literal(c),
                    Escape::Set(set) => self.set(&set),
                    Escape::Node(node) => Ok(node),
                }
            }
            Some('.') => Node::Any {
                newline: self.flags.dot_newline,
            },
            Some('^') if multi_line => Node::Place(Place::LineStart),
            Some('^') => Node::Place(Place::TextStart),
            Some('$') if multi_line => Node::Place(Place::LineEnd),
            Some('$') => Node::Place(Place::TextEnd),
            Some(c) => self.literal(c)?,
        };
        self.next();
        Ok(node)
    }

    fn literal(&self, c: char) -> Result<Node> {
        let ignore_case = self.flags.ignore_case;
        if ignore_case && !c.is_ascii() {
            return self.set(&regex_syntax::escape(&c.to_string()));
        }
        let c = if ignore_case {
            c.to_ascii_lowercase()
        } else {
            c
        };
        Ok(Node::Text {
            text: c.to_string(),
            ignore_case,
        })
    }

    fn set(&self, source: &str) -> Result<Node> {
        class::set(source, self.flags.ignore_case)
            .map(Node::Set)
            .ok_or_else(|| self.error("this set of characters is not valid"))
    }

    /// Reads what follows a backslash. `\1` to `\9` are texts that an earlier group matched.
    fn escape(&mut self, in_class: bool) -> Result<Escape> {
        let start = self.at;
        self.at += 1;
        let Some(c) = self.next() else {
            return Err(self.error("nothing follows the backslash"));
        };
        let place = |place| Ok(Escape::Node(Node::Place(place)));
        match c {
            '1'..='9' if !in_class => {
                while self.peek().is_some_and(|c| c.is_ascii_digit()) {
                    self.at += 1;
                }
                let group = self.source[start + 1..self.at].parse();
                Ok(Escape::Node(Node::Same {
                    group: group.map_err(|_| self.error("there is no such group"))?,
                    ignore_case: self.flags.ignore_case,
                }))
            }
            'A' if !in_class => place(Place::TextStart),
            'z' if !in_class => place(Place::TextEnd),
            'b' if !in_class => place(Place::WordEdge),
            'B' if !in_class => place(Place::NotWordEdge),
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => {
                Ok(Escape::Set(self.source[start..self.at].to_owned()))
            }
            'h' => Ok(Escape::Set("[0-9A-Fa-f]".to_owned())),
            'H' => Ok(Escape::Set("[^0-9A-Fa-f]".to_owned())),
            'p' | 'P' => {
                if self.next() == Some('{') {
                    let Some(end) = self.rest().find('}') else {
                        return Err(self.error("the name has no end"));
                    };
                    self.at += end + 1;
                }
                Ok(Escape::Set(self.source[start..self.at].to_owned()))
            }
            'x' => self.hex(2),
            'u' => self.hex(4),
            'U' => self.hex(8),
            'a' => Ok(Escape::Char('\x07')),
            'b' => Ok(Escape::Char('\x08')),
            'e' => Ok(Escape::Char('\x1b')),
            'f' => Ok(Escape::Char('\x0c')),
            'n' => Ok(Escape::Char('\n')),
            'r' => Ok(Escape::Char('\r')),
            't' => Ok(Escape::Char('\t')),
            'v' => Ok(Escape::Char('\x0b')),
            c if c.is_ascii_alphanumeric() => Err(self.error("this has no meaning here")),
            c => Ok(Escape::Char(c)),
        }
    }

    /// The number of a character, as `digits` digits or in braces.
    fn hex(&mut self, digits: usize) -> Result<Escape> {
        let rest = self.rest();
        let (number, len) = match rest.strip_prefix('{') {
            Some(inside) => {
                let end = inside.find('}').unwrap_or(0);
                (&inside[..end], end + 2)
            }
            None => (rest.get(..digits).unwrap_or(""), digits),
        };
        let c = match number.bytes().all(|b| b.is_ascii_hexdigit()) {
            true => u32::from_str_radix(number, 16)
                .ok()
                .and_then(char::from_u32),
            false => None,
        };
        let c = c.ok_or_else(|| self.error("this is not a character"))?;
        self.at += len;
        Ok(Escape::Char(c))
    }

    fn class(&mut self) -> Result<Node> {
        let mut source = String::from("[");
        self.at += 1;
        // A closing bracket right after the start is one of the characters.
        for start in ["^", "]"] {
            if self.take(start) {
                source.push_str(start);
            }
        }
        let mut open = 1;
        while open > 0 {
            if self.peek() == Some('\\') {
                match self.escape(true)? {
                    Escape::Char(c) => regex_syntax::escape_into(&c.to_string(), &mut source),
                    Escape::Set(set) => source.push_str(&set),
                    Escape::Node(_) => return Err(self.error("this can't be in a set")),
                }
                continue;
            }
            let Some(c) = self.next() else {
                return Err(self.error("the set has no end"));
            };
            match c {
                '[' => open += 1,
                ']' => open -= 1,
                _ => {}
            }
            source.push(c);
        }
        self.set(&source)
    }

    fn group(&mut self) -> Result<Node> {
        self.at += 1;
        self.skip_space()?;
        for (start, behind, negative) in [
            ("?=", false, false),
            ("?!", false, true),
            ("?<=", true, false),
            ("?<!", true, true),
        ] {
            if self.take(start) {
                return Ok(Node::Look {
                    node: Box::new(self.inside()?),
                    behind,
                    negative,
                });
            }
        }
        if self.take("?>") {
            return Ok(Node::Atomic(Box::new(self.inside()?)));
        }
        if self.take("?") {
            return self.flag_group();
        }
        self.groups += 1;
        let group = self.groups;
        Ok(Node::Group(group, Box::new(self.inside()?)))
    }

    /// The rest of a group, up to its closing bracket.
    fn inside(&mut self) -> Result<Node> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.error("too many groups inside each other"));
        }
        let flags = self.flags;
        let node = self.either()?;
        if !self.take(")") {
            return Err(self.error("the group has no end"));
        }
        self.flags = flags;
        self.depth -= 1;
        Ok(node)
    }

    /// `(?i)`, which counts for the rest of the group around it, or `(?i:...)`.
    fn flag_group(&mut self) -> Result<Node> {
        let before = self.flags;
        let mut on = true;
        loop {
            self.skip_space()?;
            match self.next() {
                Some('i') => self.flags.ignore_case = on,
                Some('m') => self.flags.multi_line = on,
                Some('s') => self.flags.dot_newline = on,
                Some('U') => self.flags.swap_greed = on,
                Some('x') => self.flags.spaced = on,
                Some('u') if on => {}
                Some('-') if on => on = false,
                Some(')') => return Ok(Node::Empty),
                Some(':') => {
                    let node = self.inside()?;
                    self.flags = before;
                    return Ok(node);
                }
                _ => return Err(self.error("this kind of group isn't known")),
            }
        }
    }
}

/// Adds to a sequence, and joins text that follows text.
fn push(nodes: &mut Vec<Node>, node: Node) {
    if let Node::Text { text, ignore_case } = &node {
        if let Some(Node::Text {
            text: last,
            ignore_case: same,
        }) = nodes.last_mut()
        {
            if same == ignore_case {
                last.push_str(text);
                return;
            }
        }
    }
    nodes.push(node);
}
