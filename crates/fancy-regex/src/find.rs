//! Follows the steps of a pattern through a text.

use std::cell::RefCell;

use crate::class::is_word;
use crate::parse::Place;
use crate::program::{Loop, One, Op, Order, Program};
use crate::{Error, Match, Result};

/// A search that goes back more often than this counts as finding nothing.
const MAX_RETRIES: usize = 1_000_000;
/// After this many, a search remembers what it tried. A loop inside a loop can split a text in
/// millions of ways that all fail at the same place.
const REMEMBER_AFTER: usize = 2_000;
/// The most bits to remember, one for each step at each position.
const MAX_SEEN: usize = 1 << 23;
const UNSET: u32 = u32::MAX;

/// What to try later, if the way taken now leads nowhere.
#[derive(Debug, Clone, Copy)]
enum Later {
    Go {
        op: u32,
        at: u32,
    },
    /// Puts back what a slot held before.
    Slot {
        slot: u32,
        old: u32,
    },
    /// The loop before `op` gives back one character, down to `least`.
    Shorter {
        op: u32,
        least: u32,
        at: u32,
    },
    /// The loop at `op` takes one character more, up to `left` times.
    Longer {
        op: u32,
        at: u32,
        left: u32,
    },
}

/// Kept from one search to the next, because coloring a line takes hundreds of them.
#[derive(Default)]
struct Space {
    slots: Vec<u32>,
    later: Vec<Later>,
    /// A bit for each step at each position that was tried.
    seen: Vec<u64>,
    /// The bits set while in a look-around or an atomic group.
    seen_inside: Vec<usize>,
}

pub fn find(program: &Program, text: &str, from: usize) -> Result<Option<Vec<Option<Match>>>> {
    thread_local!(static SPACE: RefCell<Space> = RefCell::default());
    if program.at_text_start && from > 0 {
        return Ok(None);
    }
    SPACE.with_borrow_mut(|space| {
        space.later.clear();
        space.slots.clear();
        space.slots.resize(program.slots, UNSET);
        let states = program.ops.len() * (text.len() + 1);
        let mut search = Search {
            program,
            text,
            space,
            retries: 0,
            can_remember: program.can_remember && states <= MAX_SEEN,
            depth: 0,
        };
        let found = search.find(from);
        // Hardly any search needs these.
        space.seen = Vec::new();
        space.seen_inside = Vec::new();
        found
    })
}

struct Search<'a> {
    program: &'a Program,
    text: &'a str,
    space: &'a mut Space,
    retries: usize,
    can_remember: bool,
    /// How many look-arounds and atomic groups the search is in.
    depth: usize,
}

impl Search<'_> {
    fn find(&mut self, from: usize) -> Result<Option<Vec<Option<Match>>>> {
        let bytes = self.text.as_bytes();
        let mut start = from;
        while start <= bytes.len() {
            if let Some(wanted) = &self.program.start {
                match bytes[start..]
                    .iter()
                    .position(|&b| wanted.bytes.contains(b))
                {
                    Some(skip) => start += skip,
                    None if wanted.end => start = bytes.len(),
                    None => return Ok(None),
                }
            }
            if self.text.is_char_boundary(start) {
                if let Some(end) = self.run(0, start)? {
                    self.space.slots[0] = start as u32;
                    self.space.slots[1] = end as u32;
                    return Ok(Some(self.groups()));
                }
            }
            if self.program.at_text_start {
                return Ok(None);
            }
            start += 1;
        }
        Ok(None)
    }

    fn groups(&self) -> Vec<Option<Match>> {
        let slots = &self.space.slots[..(self.program.groups + 1) * 2];
        slots
            .chunks_exact(2)
            .map(|slots| {
                (slots[0] != UNSET && slots[1] != UNSET).then(|| Match {
                    start: slots[0] as usize,
                    end: slots[1] as usize,
                })
            })
            .collect()
    }

    /// Runs up to `Done` and returns where that is. What could still be tried stays in `later`.
    fn run(&mut self, op: usize, at: usize) -> Result<Option<usize>> {
        let program = self.program;
        let bottom = self.space.later.len();
        let (mut op, mut at) = (op, at);
        loop {
            let next = match program.ops[op] {
                Op::Done => return Ok(Some(at)),
                Op::One(one) => self.one(one, at).map(|end| (op + 1, end)),
                Op::Text {
                    ignore_case,
                    len,
                    at: from,
                } => {
                    let from = from as usize;
                    let text = &program.text[from..from + usize::from(len)];
                    self.same(text, at, ignore_case).map(|end| (op + 1, end))
                }
                Op::Loop(index) => self.repeat(index, op, at).map(|end| (op + 1, end)),
                Op::OrElse(_) | Op::First(_) if self.was_seen(op, at) => None,
                Op::OrElse(other) => {
                    self.later(other as usize, at);
                    Some((op + 1, at))
                }
                Op::First(other) => {
                    self.later(op + 1, at);
                    Some((other as usize, at))
                }
                Op::Jump(to) => Some((to as usize, at)),
                Op::Switch(index) => {
                    let switch = &program.switches[index as usize];
                    self.char(at).and_then(|c| {
                        let key = if switch.ignore_case { lower(c) } else { c };
                        let way = switch.ways.binary_search_by_key(&key, |way| way.0).ok()?;
                        Some((switch.ways[way].1 as usize, at + c.len_utf8()))
                    })
                }
                Op::Save(slot) => {
                    let old = std::mem::replace(&mut self.space.slots[slot as usize], at as u32);
                    self.space.later.push(Later::Slot { slot, old });
                    Some((op + 1, at))
                }
                Op::Stuck { slot, end } => match self.space.slots[usize::from(slot)] == at as u32 {
                    true => Some((end as usize, at)),
                    false => Some((op + 1, at)),
                },
                Op::Place(place) => self.is_at(place, at).then_some((op + 1, at)),
                Op::Back(count) => self.back(count, at).map(|at| (op + 1, at)),
                Op::Look { negative, end } => {
                    let bottom = self.space.later.len();
                    let found = self.run_inside(op + 1, at)?.is_some();
                    match (found, negative) {
                        (true, true) => self.undo(bottom),
                        (true, false) => self.settle(bottom),
                        _ => {}
                    }
                    (found != negative).then_some((end as usize, at))
                }
                Op::Atomic { end } => {
                    let bottom = self.space.later.len();
                    let stop = self.run_inside(op + 1, at)?;
                    self.settle(bottom);
                    stop.map(|at| (end as usize, at))
                }
                Op::Same { ignore_case, group } => {
                    let slot = group as usize * 2;
                    match self.space.slots[slot..slot + 2] {
                        [UNSET, _] | [_, UNSET] => None,
                        [start, end] => {
                            let text = self.text;
                            let earlier = &text[start as usize..end as usize];
                            match ignore_case {
                                true => self.same(&earlier.to_ascii_lowercase(), at, true),
                                false => self.same(earlier, at, false),
                            }
                            .map(|end| (op + 1, end))
                        }
                        _ => None,
                    }
                }
            };
            (op, at) = match next {
                Some(next) => next,
                None => match self.retry(bottom)? {
                    Some(next) => next,
                    None => return Ok(None),
                },
            };
        }
    }

    /// Runs a look-around or an atomic group.
    fn run_inside(&mut self, op: usize, at: usize) -> Result<Option<usize>> {
        let before = self.space.seen_inside.len();
        self.depth += 1;
        let end = self.run(op, at)?;
        self.depth -= 1;
        if end.is_some() {
            // Some of these led to the end, so they may be tried again.
            for bit in &self.space.seen_inside[before..] {
                self.space.seen[bit / 64] &= !(1 << (bit % 64));
            }
        }
        self.space.seen_inside.truncate(before);
        Ok(end)
    }

    /// Whether this step was tried at this position before, which means that it leads nowhere.
    fn was_seen(&mut self, op: usize, at: usize) -> bool {
        if self.retries < REMEMBER_AFTER || !self.can_remember {
            return false;
        }
        let width = self.text.len() + 1;
        let space = &mut *self.space;
        if space.seen.is_empty() {
            let bits = self.program.ops.len() * width;
            space.seen.resize(bits.div_ceil(64), 0);
        }
        let bit = op * width + at;
        let word = &mut space.seen[bit / 64];
        let seen = *word >> (bit % 64) & 1 == 1;
        *word |= 1 << (bit % 64);
        if !seen && self.depth > 0 {
            space.seen_inside.push(bit);
        }
        seen
    }

    fn later(&mut self, op: usize, at: usize) {
        self.space.later.push(Later::Go {
            op: op as u32,
            at: at as u32,
        });
    }

    /// Takes up the last thing that was left to try, but nothing from before `bottom`.
    fn retry(&mut self, bottom: usize) -> Result<Option<(usize, usize)>> {
        self.retries += 1;
        if self.retries > MAX_RETRIES {
            return Err(Error::TooManySteps);
        }
        while self.space.later.len() > bottom {
            match self.space.later.pop() {
                Some(Later::Go { op, at }) => return Ok(Some((op as usize, at as usize))),
                Some(Later::Slot { slot, old }) => self.space.slots[slot as usize] = old,
                Some(Later::Shorter { op, least, at }) => {
                    let Some(at) = self.back(1, at as usize) else {
                        continue;
                    };
                    if at > least as usize {
                        self.space.later.push(Later::Shorter {
                            op,
                            least,
                            at: at as u32,
                        });
                    }
                    // Under the number of the loop, because the step after it has its own.
                    if !self.was_seen(op as usize - 1, at) {
                        return Ok(Some((op as usize, at)));
                    }
                }
                Some(Later::Longer { op, at, left }) => {
                    let Op::Loop(index) = self.program.ops[op as usize] else {
                        continue;
                    };
                    let one = self.program.loops[index as usize].one;
                    if let Some(at) = self.one(one, at as usize) {
                        if left > 1 {
                            self.space.later.push(Later::Longer {
                                op,
                                at: at as u32,
                                left: left - 1,
                            });
                        }
                        if !self.was_seen(op as usize, at) {
                            return Ok(Some((op as usize + 1, at)));
                        }
                    }
                }
                None => break,
            }
        }
        Ok(None)
    }

    /// Forgets the other ways, but not how to put the slots back.
    fn settle(&mut self, bottom: usize) {
        let later = &mut self.space.later;
        let mut kept = bottom;
        for i in bottom..later.len() {
            if matches!(later[i], Later::Slot { .. }) {
                later[kept] = later[i];
                kept += 1;
            }
        }
        later.truncate(kept);
    }

    /// Forgets the other ways and puts the slots back.
    fn undo(&mut self, bottom: usize) {
        while self.space.later.len() > bottom {
            if let Some(Later::Slot { slot, old }) = self.space.later.pop() {
                self.space.slots[slot as usize] = old;
            }
        }
    }

    fn repeat(&mut self, index: u32, op: usize, at: usize) -> Option<usize> {
        let Loop {
            one,
            min,
            max,
            order,
        } = self.program.loops[index as usize];
        let mut least = at;
        for _ in 0..min {
            least = self.one(one, least)?;
        }
        if min == max {
            return Some(least);
        }
        if order == Order::ShortestFirst {
            self.space.later.push(Later::Longer {
                op: op as u32,
                at: least as u32,
                left: max - min,
            });
            return Some(least);
        }

        let mut end = least;
        for _ in min..max {
            match self.one(one, end) {
                Some(next) => end = next,
                None => break,
            }
        }
        if order == Order::LongestFirst && end > least {
            self.space.later.push(Later::Shorter {
                op: op as u32 + 1,
                least: least as u32,
                at: end as u32,
            });
        }
        Some(end)
    }

    fn char(&self, at: usize) -> Option<char> {
        match *self.text.as_bytes().get(at)? {
            byte if byte.is_ascii() => Some(byte as char),
            _ => self.text[at..].chars().next(),
        }
    }

    /// Where it goes on if `one` takes the character at `at`.
    fn one(&self, one: One, at: usize) -> Option<usize> {
        let c = self.char(at)?;
        let fits = match one {
            One::Char(wanted) => c == wanted,
            One::Letter(letter) => lower(c) == letter as char,
            One::Set(set) => self.program.sets[usize::from(set)].contains(c),
            One::Any { newline } => newline || c != '\n',
        };
        fits.then(|| at + c.len_utf8())
    }

    /// Where `text` ends if it comes at `at`. With `ignore_case` it is in lower case.
    fn same(&self, text: &str, at: usize, ignore_case: bool) -> Option<usize> {
        if !ignore_case {
            let found = self.text.as_bytes()[at..].starts_with(text.as_bytes());
            return found.then(|| at + text.len());
        }
        let mut end = at;
        for wanted in text.chars() {
            let c = self.char(end)?;
            if lower(c) != wanted {
                return None;
            }
            end += c.len_utf8();
        }
        Some(end)
    }

    fn back(&self, count: u32, at: usize) -> Option<usize> {
        let mut at = at;
        for _ in 0..count {
            at -= self.text[..at].chars().next_back()?.len_utf8();
        }
        Some(at)
    }

    fn is_at(&self, place: Place, at: usize) -> bool {
        let bytes = self.text.as_bytes();
        match place {
            Place::TextStart => at == 0,
            Place::TextEnd => at == bytes.len(),
            Place::LineStart => at == 0 || bytes[at - 1] == b'\n',
            Place::LineEnd => at == bytes.len() || bytes[at] == b'\n',
            Place::WordEdge => self.is_word_edge(at),
            Place::NotWordEdge => !self.is_word_edge(at),
        }
    }

    fn is_word_edge(&self, at: usize) -> bool {
        let before = self.text[..at].chars().next_back().is_some_and(is_word);
        before != self.char(at).is_some_and(is_word)
    }
}

/// ASCII letters in lower case, and the two characters that count as one of them.
fn lower(c: char) -> char {
    match c {
        '\u{212a}' => 'k',
        '\u{17f}' => 's',
        c => c.to_ascii_lowercase(),
    }
}
