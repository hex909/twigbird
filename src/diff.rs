//! What changed between two texts.
//!
//! A diff keeps both texts once and a list of blocks. The rows on screen and the changed words
//! in them are worked out when they are needed, as they would take many times the memory.

use std::ops::Range;

use similar::{Algorithm, ChangeTag, DiffOp, TextDiff};

use crate::text::{without_cr, Text};

/// Longer lines are only marked as a whole.
const MAX_WORDS_LINE: usize = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffViewMode {
    SideBySide,
    Inline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    Context,
    Added,
    Removed,
}

/// Lines are counted from 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitRow {
    pub left: Option<usize>,
    pub right: Option<usize>,
    pub changed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineRow {
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub kind: LineKind,
}

/// Lines that are all the same, or all changed.
struct Block {
    changed: bool,
    old: Range<u32>,
    new: Range<u32>,
    /// The row it starts at in each view.
    split_row: u32,
    inline_row: u32,
}

impl Block {
    fn split_len(&self) -> u32 {
        (self.old.end - self.old.start).max(self.new.end - self.new.start)
    }

    fn inline_len(&self) -> u32 {
        let old = self.old.end - self.old.start;
        match self.changed {
            true => old + self.new.end - self.new.start,
            false => old,
        }
    }
}

pub struct ComputedDiff {
    pub title: String,
    pub subtitle: String,
    pub is_binary: bool,
    pub additions: usize,
    pub deletions: usize,
    pub old: Text,
    pub new: Text,
    blocks: Vec<Block>,
}

impl ComputedDiff {
    pub fn empty(title: impl Into<String>, subtitle: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: subtitle.into(),
            is_binary: false,
            additions: 0,
            deletions: 0,
            old: Text::default(),
            new: Text::default(),
            blocks: Vec::new(),
        }
    }

    pub fn binary(title: impl Into<String>, subtitle: impl Into<String>) -> Self {
        Self {
            is_binary: true,
            ..Self::empty(title, subtitle)
        }
    }

    /// The bytes this takes in memory.
    pub fn memory(&self) -> usize {
        self.old.memory() + self.new.memory() + self.blocks.capacity() * size_of::<Block>()
    }

    pub fn split_rows(&self) -> usize {
        let last = self.blocks.last();
        last.map_or(0, |b| (b.split_row + b.split_len()) as usize)
    }

    pub fn inline_rows(&self) -> usize {
        let last = self.blocks.last();
        last.map_or(0, |b| (b.inline_row + b.inline_len()) as usize)
    }

    /// A row of the side-by-side view.
    pub fn split_row(&self, row: usize) -> SplitRow {
        let after = |b: &Block| b.split_row as usize <= row;
        let block = &self.blocks[self.blocks.partition_point(after) - 1];
        let at = row - block.split_row as usize;
        SplitRow {
            left: nth(&block.old, at),
            right: nth(&block.new, at),
            changed: block.changed,
        }
    }

    /// A row of the inline view. In a changed block, the old lines come before the new ones.
    pub fn inline_row(&self, row: usize) -> InlineRow {
        let after = |b: &Block| b.inline_row as usize <= row;
        let block = &self.blocks[self.blocks.partition_point(after) - 1];
        let at = row - block.inline_row as usize;
        if !block.changed {
            return InlineRow {
                old_line: nth(&block.old, at),
                new_line: nth(&block.new, at),
                kind: LineKind::Context,
            };
        }
        match nth(&block.old, at) {
            Some(line) => InlineRow {
                old_line: Some(line),
                new_line: None,
                kind: LineKind::Removed,
            },
            None => InlineRow {
                old_line: None,
                new_line: nth(&block.new, at - block.old.len()),
                kind: LineKind::Added,
            },
        }
    }

    /// The old and the new line that a changed line is compared with, if it has a partner.
    pub fn pair(&self, inline: InlineRow) -> Option<(usize, usize)> {
        let block = self.blocks.iter().find(|b| {
            b.changed
                && match (inline.old_line, inline.new_line) {
                    (Some(line), None) => b.old.contains(&(line as u32)),
                    (None, Some(line)) => b.new.contains(&(line as u32)),
                    _ => false,
                }
        })?;
        let at = match (inline.old_line, inline.new_line) {
            (Some(line), _) => line - block.old.start as usize,
            (_, line) => line? - block.new.start as usize,
        };
        Some((nth(&block.old, at)?, nth(&block.new, at)?))
    }

    /// The first rows with a change, side by side and inline.
    pub fn first_change(&self) -> (usize, usize) {
        let block = self.blocks.iter().find(|b| b.changed);
        block.map_or((0, 0), |b| (b.split_row as usize, b.inline_row as usize))
    }

    /// The bytes that differ between an old and a new line.
    pub fn changed_words(&self, old: usize, new: usize) -> [Vec<Range<usize>>; 2] {
        changed_words(shown(self.old.line(old)), shown(self.new.line(new)))
    }
}

/// A line without the `\r` that mixed line endings leave.
pub fn shown(line: &str) -> &str {
    line.trim_end_matches('\r')
}

fn nth(lines: &Range<u32>, at: usize) -> Option<usize> {
    (at < lines.len()).then(|| lines.start as usize + at)
}

/// Compares two texts line by line.
pub fn compute_diff(
    title: impl Into<String>,
    subtitle: impl Into<String>,
    old_text: impl Into<String>,
    new_text: impl Into<String>,
) -> ComputedDiff {
    let (old_text, new_text) = (old_text.into(), new_text.into());
    if old_text.as_bytes().contains(&0) || new_text.as_bytes().contains(&0) {
        return ComputedDiff::binary(title, subtitle);
    }

    let mut diff = ComputedDiff::empty(title, subtitle);
    // Git on Windows stores "\n" but writes "\r\n" to disk. Comparing those as
    // they are would mark every line as changed.
    diff.old = Text::new(without_cr(old_text));
    diff.new = Text::new(without_cr(new_text));

    let (mut split_row, mut inline_row) = (0, 0);
    for op in compare(&diff.old, &diff.new) {
        let (tag, old, new) = op.as_tag_tuple();
        let changed = tag != similar::DiffTag::Equal;
        if changed {
            diff.deletions += old.len();
            diff.additions += new.len();
        }
        let block = Block {
            changed,
            old: old.start as u32..old.end as u32,
            new: new.start as u32..new.end as u32,
            split_row,
            inline_row,
        };
        split_row += block.split_len();
        inline_row += block.inline_len();
        diff.blocks.push(block);
    }
    diff.blocks.shrink_to_fit();
    diff
}

/// Compares lines with their line break, so that one missing at the end counts as a change.
fn compare(old: &Text, new: &Text) -> Vec<DiffOp> {
    let lines = |text: &Text| text.written_lines();
    let line = |text: &'_ Text, index: usize| text.line_range(index);
    let same = |a: usize, b: usize| {
        let (a, b) = (line(old, a), line(new, b));
        old.as_str()[a.clone()] == new.as_str()[b.clone()]
            && (a.end < old.len()) == (b.end < new.len())
    };

    // Most lines of a big file are the same at both ends. They need no table.
    let shorter = lines(old).min(lines(new));
    let head = (0..shorter).take_while(|&i| same(i, i)).count();
    let tail = (0..shorter - head)
        .take_while(|&i| same(lines(old) - 1 - i, lines(new) - 1 - i))
        .count();

    fn middle(text: &Text, lines: Range<usize>) -> Vec<&str> {
        lines
            .map(|i| {
                let range = text.line_range(i);
                &text.as_str()[range.start..(range.end + 1).min(text.len())]
            })
            .collect()
    }
    let old_middle = middle(old, head..lines(old) - tail);
    let new_middle = middle(new, head..lines(new) - tail);
    let mut ops = Vec::new();
    let mut push = |op: DiffOp| {
        // Two blocks of equal lines next to each other are one.
        match (ops.last_mut(), op) {
            (
                Some(DiffOp::Equal { len, .. }),
                DiffOp::Equal { len: more, .. },
            ) => *len += more,
            _ => ops.push(op),
        }
    };
    if head > 0 {
        push(DiffOp::Equal {
            old_index: 0,
            new_index: 0,
            len: head,
        });
    }
    let found = TextDiff::configure()
        .algorithm(Algorithm::Myers)
        .diff_slices(&old_middle, &new_middle);
    for op in found.ops() {
        let (tag, a, b) = op.as_tag_tuple();
        let (old_index, new_index) = (a.start + head, b.start + head);
        push(match tag {
            similar::DiffTag::Equal => DiffOp::Equal {
                old_index,
                new_index,
                len: a.len(),
            },
            similar::DiffTag::Delete => DiffOp::Delete {
                old_index,
                old_len: a.len(),
                new_index,
            },
            similar::DiffTag::Insert => DiffOp::Insert {
                old_index,
                new_index,
                new_len: b.len(),
            },
            similar::DiffTag::Replace => DiffOp::Replace {
                old_index,
                old_len: a.len(),
                new_index,
                new_len: b.len(),
            },
        });
    }
    if tail > 0 {
        push(DiffOp::Equal {
            old_index: lines(old) - tail,
            new_index: lines(new) - tail,
            len: tail,
        });
    }
    ops
}

fn changed_words(old: &str, new: &str) -> [Vec<Range<usize>>; 2] {
    let mut changed = [Vec::new(), Vec::new()];
    if old.len() > MAX_WORDS_LINE || new.len() > MAX_WORDS_LINE {
        return changed;
    }
    let mut at = [0, 0];
    for change in TextDiff::from_words(old, new).iter_all_changes() {
        let len = change.value().len();
        let sides: &[usize] = match change.tag() {
            ChangeTag::Equal => &[0, 1],
            ChangeTag::Delete => &[0],
            ChangeTag::Insert => &[1],
        };
        for &side in sides {
            let part = at[side]..at[side] + len;
            at[side] = part.end;
            if change.tag() != ChangeTag::Equal {
                changed[side].push(part);
            }
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// All rows as text: `=` same, `~` changed on both sides, `-` and `+` on one.
    fn split(diff: &ComputedDiff) -> Vec<String> {
        (0..diff.split_rows())
            .map(|i| {
                let row = diff.split_row(i);
                let old = row.left.map(|l| diff.old.line(l));
                let new = row.right.map(|l| diff.new.line(l));
                match (old, new) {
                    (Some(a), Some(b)) if row.changed => format!("~{a}|{b}"),
                    (Some(a), Some(b)) => {
                        assert_eq!(a, b);
                        format!("={a}")
                    }
                    (Some(a), None) => format!("-{a}"),
                    (None, Some(b)) => format!("+{b}"),
                    (None, None) => panic!("empty row {i}"),
                }
            })
            .collect()
    }

    fn inline(diff: &ComputedDiff) -> Vec<String> {
        (0..diff.inline_rows())
            .map(|i| {
                let row = diff.inline_row(i);
                match row.kind {
                    LineKind::Context => format!("={}", diff.old.line(row.old_line.unwrap())),
                    LineKind::Removed => format!("-{}", diff.old.line(row.old_line.unwrap())),
                    LineKind::Added => format!("+{}", diff.new.line(row.new_line.unwrap())),
                }
            })
            .collect()
    }

    #[test]
    fn rows_of_both_views() {
        let diff = compute_diff("a", "", "a\nb\nc\nd\ne\n", "a\nB\nC\nX\nd\ne\nf\n");
        assert_eq!((diff.additions, diff.deletions), (4, 2));
        assert_eq!(split(&diff), ["=a", "~b|B", "~c|C", "+X", "=d", "=e", "+f"]);
        assert_eq!(
            inline(&diff),
            ["=a", "-b", "-c", "+B", "+C", "+X", "=d", "=e", "+f"]
        );
        assert_eq!(diff.first_change(), (1, 1));
        let pair = |i| diff.pair(diff.inline_row(i));
        assert_eq!(pair(0), None);
        assert_eq!((pair(2), pair(4), pair(5)), (Some((2, 2)), Some((2, 2)), None));
    }

    #[test]
    fn new_deleted_and_equal_texts() {
        let new = compute_diff("a", "", "", "a\nb\n");
        assert_eq!(split(&new), ["+a", "+b"]);
        let gone = compute_diff("a", "", "a\nb", "");
        assert_eq!((split(&gone).len(), gone.deletions), (2, 2));
        let same = compute_diff("a", "", "a\n\nb\n", "a\n\nb\n");
        assert_eq!((split(&same).len(), same.additions + same.deletions), (3, 0));
        assert_eq!(compute_diff("a", "", "", "").split_rows(), 0);
        // Only the line break at the end differs.
        let end = compute_diff("a", "", "a\nb", "a\nb\n");
        assert_eq!((end.additions, end.deletions), (1, 1));
        assert!(compute_diff("a", "", "a\0", "b").is_binary);
    }

    /// The equal ends are left out of the comparison. It has to stay a correct one.
    #[test]
    fn rows_always_add_up_to_both_texts() {
        let mut seed = 7u32;
        let mut random = |below: u32| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) % below
        };
        for _ in 0..500 {
            let mut text = |_| -> String {
                (0..random(12)).map(|_| format!("{}\n", random(4))).collect()
            };
            let (old, new) = (text(0), text(1));
            let diff = compute_diff("a", "", old.as_str(), new.as_str());
            let rows = inline(&diff);
            let side = |skip: char| -> String {
                let kept = rows.iter().filter(|r| !r.starts_with(skip));
                kept.map(|r| format!("{}\n", &r[1..])).collect()
            };
            assert_eq!((side('+'), side('-')), (old, new));
            split(&diff);
        }
    }
}
