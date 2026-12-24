use similar::{ChangeTag, TextDiff};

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

#[derive(Debug, Clone)]
pub struct DiffSegment {
    pub text: String,
    pub emphasized: bool,
}

#[derive(Debug, Clone)]
pub struct DiffLine {
    pub line_num: usize,
    pub kind: LineKind,
    pub segments: Vec<DiffSegment>,
    pub raw: String,
}

#[derive(Debug, Clone)]
pub struct SideBySideRow {
    pub left: Option<DiffLine>,
    pub right: Option<DiffLine>,
}

#[derive(Debug, Clone)]
pub struct InlineRow {
    pub old_line: Option<usize>,
    pub new_line: Option<usize>,
    pub kind: LineKind,
    pub segments: Vec<DiffSegment>,
    pub raw: String,
}

#[derive(Debug, Clone)]
pub struct ComputedDiff {
    pub title: String,
    pub subtitle: String,
    pub is_binary: bool,
    pub additions: usize,
    pub deletions: usize,
    pub side_by_side: Vec<SideBySideRow>,
    pub inline: Vec<InlineRow>,
}

impl ComputedDiff {
    pub fn empty(title: impl Into<String>, subtitle: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: subtitle.into(),
            is_binary: false,
            additions: 0,
            deletions: 0,
            side_by_side: Vec::new(),
            inline: Vec::new(),
        }
    }

    pub fn binary(title: impl Into<String>, subtitle: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            subtitle: subtitle.into(),
            is_binary: true,
            additions: 0,
            deletions: 0,
            side_by_side: Vec::new(),
            inline: Vec::new(),
        }
    }
}

/// Computes both side-by-side and inline diffs with word-level emphasis.
pub fn compute_diff(
    title: impl Into<String>,
    subtitle: impl Into<String>,
    old_text: &str,
    new_text: &str,
) -> ComputedDiff {
    let title = title.into();
    let subtitle = subtitle.into();

    if old_text.as_bytes().contains(&0) || new_text.as_bytes().contains(&0) {
        return ComputedDiff::binary(title, subtitle);
    }

    // Git on Windows stores "\n" but writes "\r\n" to disk. Comparing those as
    // they are would mark every line as changed.
    let old_text = old_text.replace("\r\n", "\n");
    let new_text = new_text.replace("\r\n", "\n");
    let diff = TextDiff::from_lines(&old_text, &new_text);
    let mut side_by_side = Vec::new();
    let mut inline = Vec::new();
    let mut additions = 0usize;
    let mut deletions = 0usize;

    let mut old_line_no = 1usize;
    let mut new_line_no = 1usize;

    for op in diff.ops() {
        let mut removed_lines: Vec<(usize, String)> = Vec::new();
        let mut added_lines: Vec<(usize, String)> = Vec::new();

        for change in diff.iter_changes(op) {
            let text = change.value().trim_end_matches(&['\r', '\n'][..]).to_string();
            match change.tag() {
                ChangeTag::Equal => {
                    flush_paired_changes(
                        &mut removed_lines,
                        &mut added_lines,
                        &mut side_by_side,
                        &mut inline,
                    );
                    let segs = vec![DiffSegment {
                        text: text.clone(),
                        emphasized: false,
                    }];
                    side_by_side.push(SideBySideRow {
                        left: Some(DiffLine {
                            line_num: old_line_no,
                            kind: LineKind::Context,
                            segments: segs.clone(),
                            raw: text.clone(),
                        }),
                        right: Some(DiffLine {
                            line_num: new_line_no,
                            kind: LineKind::Context,
                            segments: segs.clone(),
                            raw: text.clone(),
                        }),
                    });
                    inline.push(InlineRow {
                        old_line: Some(old_line_no),
                        new_line: Some(new_line_no),
                        kind: LineKind::Context,
                        segments: segs,
                        raw: text,
                    });
                    old_line_no += 1;
                    new_line_no += 1;
                }
                ChangeTag::Delete => {
                    deletions += 1;
                    removed_lines.push((old_line_no, text));
                    old_line_no += 1;
                }
                ChangeTag::Insert => {
                    additions += 1;
                    added_lines.push((new_line_no, text));
                    new_line_no += 1;
                }
            }
        }

        flush_paired_changes(
            &mut removed_lines,
            &mut added_lines,
            &mut side_by_side,
            &mut inline,
        );
    }

    ComputedDiff {
        title,
        subtitle,
        is_binary: false,
        additions,
        deletions,
        side_by_side,
        inline,
    }
}

fn flush_paired_changes(
    removed: &mut Vec<(usize, String)>,
    added: &mut Vec<(usize, String)>,
    side_by_side: &mut Vec<SideBySideRow>,
    inline: &mut Vec<InlineRow>,
) {
    if removed.is_empty() && added.is_empty() {
        return;
    }

    let max_len = removed.len().max(added.len());
    let mut left_lines: Vec<Option<DiffLine>> = Vec::with_capacity(max_len);
    let mut right_lines: Vec<Option<DiffLine>> = Vec::with_capacity(max_len);

    for i in 0..max_len {
        let rem = removed.get(i);
        let add = added.get(i);

        match (rem, add) {
            (Some((old_no, old_s)), Some((new_no, new_s))) => {
                let (old_segs, new_segs) = word_diff_segments(old_s, new_s);
                left_lines.push(Some(DiffLine {
                    line_num: *old_no,
                    kind: LineKind::Removed,
                    segments: old_segs,
                    raw: old_s.clone(),
                }));
                right_lines.push(Some(DiffLine {
                    line_num: *new_no,
                    kind: LineKind::Added,
                    segments: new_segs,
                    raw: new_s.clone(),
                }));
            }
            (Some((old_no, old_s)), None) => {
                left_lines.push(Some(DiffLine {
                    line_num: *old_no,
                    kind: LineKind::Removed,
                    segments: vec![DiffSegment {
                        text: old_s.clone(),
                        emphasized: false,
                    }],
                    raw: old_s.clone(),
                }));
                right_lines.push(None);
            }
            (None, Some((new_no, new_s))) => {
                left_lines.push(None);
                right_lines.push(Some(DiffLine {
                    line_num: *new_no,
                    kind: LineKind::Added,
                    segments: vec![DiffSegment {
                        text: new_s.clone(),
                        emphasized: false,
                    }],
                    raw: new_s.clone(),
                }));
            }
            (None, None) => {}
        }
    }

    // Inline view emits deletions then additions per hunk block, matching git diff readability.
    for line in left_lines.iter().flatten() {
        inline.push(InlineRow {
            old_line: Some(line.line_num),
            new_line: None,
            kind: LineKind::Removed,
            segments: line.segments.clone(),
            raw: line.raw.clone(),
        });
    }
    for line in right_lines.iter().flatten() {
        inline.push(InlineRow {
            old_line: None,
            new_line: Some(line.line_num),
            kind: LineKind::Added,
            segments: line.segments.clone(),
            raw: line.raw.clone(),
        });
    }

    for (left, right) in left_lines.into_iter().zip(right_lines) {
        side_by_side.push(SideBySideRow { left, right });
    }

    removed.clear();
    added.clear();
}

fn word_diff_segments(old_s: &str, new_s: &str) -> (Vec<DiffSegment>, Vec<DiffSegment>) {
    if old_s.len() > 500 || new_s.len() > 500 {
        return (
            vec![DiffSegment {
                text: old_s.to_string(),
                emphasized: false,
            }],
            vec![DiffSegment {
                text: new_s.to_string(),
                emphasized: false,
            }],
        );
    }

    let diff = TextDiff::from_words(old_s, new_s);
    let mut old_segs = Vec::new();
    let mut new_segs = Vec::new();

    for change in diff.iter_all_changes() {
        let s = change.value().to_string();
        match change.tag() {
            ChangeTag::Equal => {
                old_segs.push(DiffSegment {
                    text: s.clone(),
                    emphasized: false,
                });
                new_segs.push(DiffSegment {
                    text: s,
                    emphasized: false,
                });
            }
            ChangeTag::Delete => {
                old_segs.push(DiffSegment {
                    text: s,
                    emphasized: true,
                });
            }
            ChangeTag::Insert => {
                new_segs.push(DiffSegment {
                    text: s,
                    emphasized: true,
                });
            }
        }
    }

    (old_segs, new_segs)
}
