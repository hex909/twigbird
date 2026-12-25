//! Turns the tree of a pattern into small steps.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::class::{first_byte, Bytes, Set};
use crate::parse::{Node, Pattern, Place};

/// Eight bytes each, because one language has hundreds of patterns. The numbers are places in
/// the lists of [`Program`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Op {
    /// The end of the pattern, of a look-around or of an atomic group.
    Done,
    /// A part of [`Program::text`].
    Text {
        ignore_case: bool,
        len: u16,
        at: u32,
    },
    One(One),
    Loop(u32),
    /// Goes on with the next step, and with this one if that leads nowhere.
    OrElse(u32),
    /// Goes on with this step, and with the next one if that leads nowhere.
    First(u32),
    Jump(u32),
    Switch(u32),
    /// Remembers the position.
    Save(u32),
    /// Ends the loop if the last round took no text since `Save`.
    Stuck {
        slot: u16,
        end: u32,
    },
    Place(Place),
    /// Goes this many characters back.
    Back(u32),
    Look {
        negative: bool,
        end: u32,
    },
    Atomic {
        end: u32,
    },
    Same {
        ignore_case: bool,
        group: u32,
    },
}

/// Something that takes exactly one character.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum One {
    Char(char),
    /// An ASCII letter in either case, written in lower case.
    Letter(u8),
    Set(u16),
    Any {
        newline: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Loop {
    pub one: One,
    pub min: u32,
    pub max: u32,
    pub order: Order,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Order {
    LongestFirst,
    ShortestFirst,
    LongestOnly,
}

/// Picks the way to go by the next character. Lists of keywords become a tree of these.
#[derive(Debug)]
pub struct Switch {
    pub ignore_case: bool,
    /// Sorted by character.
    pub ways: Box<[(char, u32)]>,
}

#[derive(Debug)]
pub struct Program {
    pub ops: Box<[Op]>,
    pub text: Box<str>,
    pub sets: Box<[Arc<Set>]>,
    pub loops: Box<[Loop]>,
    pub switches: Box<[Switch]>,
    /// Two for the whole match, two for each group, then those of `Stuck`.
    pub slots: usize,
    pub groups: usize,
    /// What a match can start with, if that is limited.
    pub start: Option<Start>,
    /// It can only match at the start of the text.
    pub at_text_start: bool,
    /// What a step leads to depends on nothing but the position.
    pub can_remember: bool,
}

impl Program {
    pub fn new(pattern: &Pattern) -> Result<Self, &'static str> {
        let mut builder = Builder {
            slots: (pattern.groups + 1) * 2,
            ..Builder::default()
        };
        builder.node(&pattern.node)?;
        builder.add(Op::Done);
        builder.shorten_jumps();
        builder.settle_loops();
        let start = start(&pattern.node);
        let can_remember = !builder.ops.iter().any(|op| matches!(op, Op::Same { .. }));
        Ok(Self {
            ops: builder.ops.into(),
            text: builder.text.into(),
            sets: builder.sets.into(),
            loops: builder.loops.into(),
            switches: builder.switches.into(),
            slots: builder.slots,
            groups: pattern.groups,
            start: (!start.open).then_some(start),
            at_text_start: at_text_start(&pattern.node),
            can_remember,
        })
    }
}

#[derive(Default)]
struct Builder {
    ops: Vec<Op>,
    text: String,
    sets: Vec<Arc<Set>>,
    loops: Vec<Loop>,
    switches: Vec<Switch>,
    slots: usize,
}

/// What is left of one alternative: its nodes, without the first `skip` bytes of the first one.
#[derive(Clone, Copy)]
struct Branch<'a> {
    nodes: &'a [Node],
    skip: usize,
}

impl<'a> Branch<'a> {
    fn new(node: &'a Node) -> Self {
        let nodes = match node {
            Node::Empty => &[],
            Node::Sequence(nodes) => nodes.as_slice(),
            node => std::slice::from_ref(node),
        };
        Self { nodes, skip: 0 }
    }

    /// The character it has to start with, and whether its case counts.
    fn first(&self) -> Option<(char, bool)> {
        match self.nodes.first()? {
            Node::Text { text, ignore_case } => {
                Some((text[self.skip..].chars().next()?, *ignore_case))
            }
            _ => None,
        }
    }

    fn without_first(self) -> Self {
        let (Some(Node::Text { text, .. }), Some((c, _))) = (self.nodes.first(), self.first())
        else {
            return self;
        };
        let skip = self.skip + c.len_utf8();
        if skip == text.len() {
            return Self {
                nodes: &self.nodes[1..],
                skip: 0,
            };
        }
        Self { skip, ..self }
    }
}

type Built = Result<(), &'static str>;

impl Builder {
    fn here(&self) -> u32 {
        self.ops.len() as u32
    }

    fn add(&mut self, op: Op) -> usize {
        self.ops.push(op);
        self.ops.len() - 1
    }

    /// Completes an earlier step that ends or goes on here.
    fn point_here(&mut self, op: usize) {
        let here = self.here();
        match &mut self.ops[op] {
            Op::OrElse(to) | Op::Jump(to) | Op::First(to) => *to = here,
            Op::Stuck { end, .. } | Op::Look { end, .. } | Op::Atomic { end } => *end = here,
            _ => unreachable!("only steps that go somewhere"),
        }
    }

    fn node(&mut self, node: &Node) -> Built {
        match node {
            Node::Empty => {}
            Node::Text { text, ignore_case } => self.text(text, *ignore_case),
            Node::Set(_) | Node::Any { .. } => {
                let one = self.one(node)?.expect("one character");
                self.add(Op::One(one));
            }
            Node::Sequence(nodes) => {
                for node in nodes {
                    self.node(node)?;
                }
            }
            Node::Either(nodes) => {
                let branches: Vec<_> = nodes.iter().map(Branch::new).collect();
                self.either(&branches)?;
            }
            Node::Group(group, node) => {
                self.add(Op::Save(*group as u32 * 2));
                self.node(node)?;
                self.add(Op::Save(*group as u32 * 2 + 1));
            }
            Node::Repeat {
                node,
                min,
                max,
                lazy,
            } => self.repeat(node, *min, *max, *lazy)?,
            Node::Atomic(node) => {
                let atomic = self.add(Op::Atomic { end: 0 });
                self.node(node)?;
                self.add(Op::Done);
                self.point_here(atomic);
                // One step does for the usual `\s*+`.
                if let [.., Op::Atomic { .. }, Op::Loop(index), Op::Done] = self.ops[..] {
                    if self.loops[index as usize].order == Order::LongestFirst {
                        self.loops[index as usize].order = Order::LongestOnly;
                        self.ops.truncate(atomic);
                        self.add(Op::Loop(index));
                    }
                }
            }
            Node::Look {
                node,
                behind,
                negative,
            } => {
                let look = self.add(Op::Look {
                    negative: *negative,
                    end: 0,
                });
                match behind {
                    true => self.behind(node)?,
                    false => self.node(node)?,
                }
                self.add(Op::Done);
                self.point_here(look);
            }
            Node::Place(place) => {
                self.add(Op::Place(*place));
            }
            Node::Same { group, ignore_case } => {
                self.add(Op::Same {
                    ignore_case: *ignore_case,
                    group: *group as u32,
                });
            }
        }
        Ok(())
    }

    fn text(&mut self, text: &str, ignore_case: bool) {
        let mut chars = text.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            self.add(Op::One(one_char(c, ignore_case)));
            return;
        }
        let mut rest = text;
        while !rest.is_empty() {
            let mut len = rest.len().min(usize::from(u16::MAX));
            while !rest.is_char_boundary(len) {
                len -= 1;
            }
            self.add(Op::Text {
                ignore_case,
                len: len as u16,
                at: self.text.len() as u32,
            });
            self.text.push_str(&rest[..len]);
            rest = &rest[len..];
        }
    }

    fn one(&mut self, node: &Node) -> Result<Option<One>, &'static str> {
        Ok(match node {
            Node::Text { text, ignore_case } => {
                let mut chars = text.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) => Some(one_char(c, *ignore_case)),
                    _ => None,
                }
            }
            Node::Set(set) => {
                let known = self.sets.iter().position(|known| Arc::ptr_eq(known, set));
                let index = known.unwrap_or_else(|| {
                    self.sets.push(set.clone());
                    self.sets.len() - 1
                });
                Some(One::Set(
                    index.try_into().map_err(|_| "it has too many sets")?,
                ))
            }
            Node::Any { newline } => Some(One::Any { newline: *newline }),
            _ => None,
        })
    }

    /// Tries the branches in order. Those that start with different characters exclude each
    /// other, so the next character picks the right one at once.
    fn either(&mut self, branches: &[Branch]) -> Built {
        let mut ends = Vec::new();
        let same_kind = |a: &Branch, b: &Branch| match (a.first(), b.first()) {
            (Some((_, a)), Some((_, b))) => a == b,
            _ => false,
        };
        let mut parts = branches.chunk_by(same_kind).peekable();
        while let Some(part) = parts.next() {
            let choice = parts.peek().map(|_| self.add(Op::OrElse(0)));
            match part {
                [branch] => self.branch(*branch)?,
                part => self.keywords(part, &mut ends)?,
            }
            if let Some(choice) = choice {
                ends.push(self.add(Op::Jump(0)));
                self.point_here(choice);
            }
        }
        ends.into_iter().for_each(|end| self.point_here(end));
        Ok(())
    }

    fn branch(&mut self, branch: Branch) -> Built {
        let mut nodes = branch.nodes;
        if branch.skip > 0 {
            if let Some((Node::Text { text, ignore_case }, rest)) = nodes.split_first() {
                self.text(&text[branch.skip..], *ignore_case);
                nodes = rest;
            }
        }
        nodes.iter().try_for_each(|node| self.node(node))
    }

    /// Branches that all start with text.
    fn keywords(&mut self, branches: &[Branch], ends: &mut Vec<usize>) -> Built {
        let Some((first, ignore_case)) = branches[0].first() else {
            return self.either(branches);
        };

        if branches.iter().all(|b| b.first() == branches[0].first()) {
            let mut shared = String::new();
            let mut rest = branches.to_vec();
            let mut next = Some((first, ignore_case));
            while let Some((c, _)) = next {
                shared.push(c);
                rest.iter_mut().for_each(|b| *b = b.without_first());
                next = rest[0]
                    .first()
                    .filter(|_| rest.iter().all(|b| b.first() == rest[0].first()))
                    .filter(|&(_, same)| same == ignore_case);
            }
            self.text(&shared, ignore_case);
            return self.either(&rest);
        }

        let mut groups: BTreeMap<char, Vec<Branch>> = BTreeMap::new();
        for branch in branches {
            if let Some((c, _)) = branch.first() {
                groups.entry(c).or_default().push(branch.without_first());
            }
        }
        let index = self.switches.len();
        self.add(Op::Switch(index as u32));
        // Keeps its place in the list while the branches add theirs.
        self.switches.push(Switch {
            ignore_case,
            ways: Box::default(),
        });
        let mut ways = Vec::with_capacity(groups.len());
        for (c, branches) in groups {
            ways.push((c, self.here()));
            self.either(&branches)?;
            ends.push(self.add(Op::Jump(0)));
        }
        self.switches[index].ways = ways.into();
        Ok(())
    }

    fn repeat(&mut self, node: &Node, min: u32, max: u32, lazy: bool) -> Built {
        if let Some(one) = self.one(node)? {
            let index = self.loops.len();
            self.loops.push(Loop {
                one,
                min,
                max,
                order: match lazy {
                    true => Order::ShortestFirst,
                    false => Order::LongestFirst,
                },
            });
            self.add(Op::Loop(index as u32));
            return Ok(());
        }

        if max != u32::MAX {
            for _ in 0..min {
                self.node(node)?;
            }
            let mut ends = Vec::new();
            for _ in min..max {
                ends.extend(self.optional(lazy));
                self.node(node)?;
            }
            ends.into_iter().for_each(|end| self.point_here(end));
            return Ok(());
        }

        for _ in 1..min {
            self.node(node)?;
        }
        let skip = (min == 0).then(|| self.optional(lazy)).flatten();
        let start = self.here();
        let slot = (shortest(node) == 0).then(|| {
            self.slots += 1;
            self.slots - 1
        });
        if let Some(slot) = slot {
            self.add(Op::Save(slot as u32));
        }
        self.node(node)?;
        let stuck = match slot {
            Some(slot) => Some(self.add(Op::Stuck {
                slot: slot.try_into().map_err(|_| "it has too many loops")?,
                end: 0,
            })),
            None => None,
        };
        self.add(match lazy {
            true => Op::OrElse(start),
            false => Op::First(start),
        });
        for op in [skip, stuck].into_iter().flatten() {
            self.point_here(op);
        }
        Ok(())
    }

    /// Starts a part that may be left out. Returns the step that has to know where it ends.
    fn optional(&mut self, lazy: bool) -> Option<usize> {
        Some(self.add(match lazy {
            true => Op::First(0),
            false => Op::OrElse(0),
        }))
    }

    /// Each alternative goes back by its own length.
    fn behind(&mut self, node: &Node) -> Built {
        let nodes = match node {
            Node::Either(nodes) => nodes.as_slice(),
            node => std::slice::from_ref(node),
        };
        let mut ends = Vec::new();
        for (i, node) in nodes.iter().enumerate() {
            let choice = (i + 1 < nodes.len()).then(|| self.add(Op::OrElse(0)));
            let len = width(node).ok_or("a look-behind needs a fixed length")?;
            self.add(Op::Back(len));
            self.node(node)?;
            if let Some(choice) = choice {
                ends.push(self.add(Op::Jump(0)));
                self.point_here(choice);
            }
        }
        ends.into_iter().for_each(|end| self.point_here(end));
        Ok(())
    }

    /// Goes straight to where a row of jumps leads.
    fn shorten_jumps(&mut self) {
        for i in (0..self.ops.len()).rev() {
            if let Op::Jump(to) = self.ops[i] {
                match self.ops[to as usize] {
                    op @ (Op::Jump(_) | Op::Done) => self.ops[i] = op,
                    _ => {}
                }
            }
        }
    }

    /// Giving characters back is pointless if what follows can't start with any of them.
    fn settle_loops(&mut self) {
        for i in 0..self.ops.len() {
            let Op::Loop(index) = self.ops[i] else {
                continue;
            };
            let Loop { one, order, .. } = self.loops[index as usize];
            let next = match self.ops[i + 1] {
                Op::One(One::Char(c)) => Some((c, false)),
                Op::One(One::Letter(c)) => Some((c as char, true)),
                Op::Text {
                    ignore_case, at, ..
                } => self.text[at as usize..]
                    .chars()
                    .next()
                    .map(|c| (c, ignore_case)),
                _ => None,
            };
            let Some((next, ignore_case)) = next.filter(|(c, _)| c.is_ascii()) else {
                continue;
            };
            let next = next as u8;
            let takes = |byte: u8| match one {
                One::Char(c) => c == byte as char,
                One::Letter(letter) => letter == byte.to_ascii_lowercase(),
                One::Set(set) => self.sets[usize::from(set)].has_ascii(byte),
                One::Any { newline } => newline || byte != b'\n',
            };
            // The letters K and S also have a form outside ASCII.
            let other_forms = ignore_case && matches!(next, b'k' | b's');
            let overlap =
                takes(next) || ignore_case && takes(next.to_ascii_uppercase()) || other_forms;
            if order == Order::LongestFirst && !overlap {
                self.loops[index as usize].order = Order::LongestOnly;
            }
        }
    }
}

fn one_char(c: char, ignore_case: bool) -> One {
    match ignore_case && c.is_ascii_alphabetic() {
        true => One::Letter(c as u8),
        false => One::Char(c),
    }
}

/// The smallest number of characters it can take.
fn shortest(node: &Node) -> usize {
    match node {
        Node::Empty | Node::Look { .. } | Node::Place(_) | Node::Same { .. } => 0,
        Node::Text { text, .. } => text.chars().count(),
        Node::Set(_) | Node::Any { .. } => 1,
        Node::Sequence(nodes) => nodes.iter().map(shortest).sum(),
        Node::Either(nodes) => nodes.iter().map(shortest).min().unwrap_or(0),
        Node::Group(_, node) | Node::Atomic(node) => shortest(node),
        Node::Repeat { node, min, .. } => shortest(node) * *min as usize,
    }
}

/// The number of characters it takes, if that is always the same.
fn width(node: &Node) -> Option<u32> {
    match node {
        Node::Empty | Node::Look { .. } | Node::Place(_) => Some(0),
        Node::Text { text, .. } => Some(text.chars().count() as u32),
        Node::Set(_) | Node::Any { .. } => Some(1),
        Node::Sequence(nodes) => nodes.iter().map(width).sum(),
        Node::Either(nodes) => {
            let first = width(nodes.first()?)?;
            nodes
                .iter()
                .all(|node| width(node) == Some(first))
                .then_some(first)
        }
        Node::Group(_, node) | Node::Atomic(node) => width(node),
        Node::Repeat { node, min, max, .. } => (min == max).then_some(width(node)? * min),
        Node::Same { .. } => None,
    }
}

/// What the text has to go on with for a match.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Start {
    pub bytes: Bytes,
    /// The end of the text will do as well.
    pub end: bool,
    /// It may take no text, so what comes after it counts too.
    open: bool,
}

impl Start {
    const ANYTHING: Self = Self {
        bytes: Bytes::NONE,
        end: false,
        open: true,
    };

    fn bytes(bytes: Bytes) -> Self {
        Self {
            bytes,
            end: false,
            open: false,
        }
    }

    fn add(&mut self, other: Self) {
        self.bytes.add_all(other.bytes);
        self.end |= other.end;
    }
}

fn start(node: &Node) -> Start {
    match node {
        Node::Text { text, ignore_case } => {
            let mut bytes = Bytes::NONE;
            let first = first_byte(text.chars().next().unwrap_or_default());
            bytes.add(first);
            if *ignore_case {
                bytes.add(first.to_ascii_uppercase());
                match first {
                    b'k' => bytes.add(first_byte('\u{212a}')),
                    b's' => bytes.add(first_byte('\u{17f}')),
                    _ => {}
                }
            }
            Start::bytes(bytes)
        }
        Node::Set(set) => Start::bytes(set.first_bytes()),
        Node::Any { newline } => Start::bytes(match newline {
            true => Bytes::ALL,
            false => Bytes::ALL.without(b'\n'),
        }),
        Node::Sequence(nodes) => {
            let mut all = Start::ANYTHING;
            for node in nodes {
                let next = start(node);
                all.add(next);
                if !next.open {
                    all.open = false;
                    break;
                }
            }
            all
        }
        Node::Either(nodes) => {
            let mut all = Start::bytes(Bytes::NONE);
            for node in nodes {
                let next = start(node);
                all.add(next);
                all.open |= next.open;
            }
            all
        }
        Node::Group(_, node) | Node::Atomic(node) => start(node),
        Node::Repeat { node, min, .. } => {
            let mut start = start(node);
            start.open |= *min == 0;
            start
        }
        Node::Look {
            node,
            behind: false,
            negative: false,
        } => match start(node) {
            start if start.open => Start::ANYTHING,
            start => start,
        },
        Node::Place(Place::TextEnd) => Start {
            end: true,
            ..Start::bytes(Bytes::NONE)
        },
        Node::Place(Place::LineEnd) => {
            let mut newline = Bytes::NONE;
            newline.add(b'\n');
            Start {
                end: true,
                ..Start::bytes(newline)
            }
        }
        Node::Empty | Node::Look { .. } | Node::Place(_) => Start::ANYTHING,
        Node::Same { .. } => Start {
            bytes: Bytes::ALL,
            end: true,
            open: true,
        },
    }
}

fn at_text_start(node: &Node) -> bool {
    match node {
        Node::Place(Place::TextStart) => true,
        Node::Sequence(nodes) => {
            let first = nodes.iter().find(|node| {
                at_text_start(node) || !matches!(node, Node::Look { .. } | Node::Place(_))
            });
            first.is_some_and(at_text_start)
        }
        Node::Either(nodes) => nodes.iter().all(at_text_start),
        Node::Group(_, node)
        | Node::Atomic(node)
        | Node::Look {
            node,
            behind: false,
            negative: false,
        } => at_text_start(node),
        Node::Repeat { node, min, .. } => *min > 0 && at_text_start(node),
        _ => false,
    }
}
