//! Drawing of code: the read-only viewer, the editor and the diffs.

use std::collections::HashMap;
use std::ops::Range;

use eframe::egui::{
    output::IMEOutput, pos2, vec2, Align, Color32, Id, Layout, Rect, ScrollArea, Sense, Ui,
    UiBuilder, Vec2,
};

use crate::code_area::{Area, AreaState, Look, Selection, GUTTER_GAP};
use crate::diff::{shown, ComputedDiff, DiffViewMode, LineKind};
use crate::editor;
use crate::highlight::{Coloring, SyntaxHighlighter};
use crate::tabs::FileTab;
use crate::text::{Place, Text};
use crate::theme;

/// Rows kept visible above a line we jump to.
pub const JUMP_CONTEXT: usize = 4;

fn line_at_offset(y: f32) -> usize {
    (y / theme::CODE_ROW).round() as usize + 1
}

fn cell_width(ui: &Ui) -> f32 {
    ui.fonts(|f| f.glyph_width(&theme::code_font(), '0'))
}

fn gutter_width(ui: &Ui, line_count: usize) -> f32 {
    let digits = line_count.max(1).to_string().len().max(3);
    digits as f32 * cell_width(ui) + 16.0 + GUTTER_GAP
}

fn offset_for_line(line: usize) -> f32 {
    line.saturating_sub(1 + JUMP_CONTEXT) as f32 * theme::CODE_ROW
}

/// A scroll area that shows `line` if one is given.
fn scroll_area(id: impl std::hash::Hash, line: Option<usize>) -> ScrollArea {
    let area = ScrollArea::both().id_salt(id).auto_shrink([false, false]);
    match line {
        Some(line) => area.vertical_scroll_offset(offset_for_line(line)),
        None => area,
    }
}

pub fn show_reader(ui: &mut Ui, tab_id: u64, file: &mut FileTab, highlighter: &SyntaxHighlighter) {
    let rows = file.text().written_lines().max(1);
    let gutter = gutter_width(ui, rows);
    let width = file.text().columns() as f32 * cell_width(ui);
    let marked = file.highlight_line;
    let name = file.rel_path.clone();
    let mut state = std::mem::take(&mut file.area);
    let scroll_to = file.scroll_to_line.take();
    let (text, coloring) = file.text_and_coloring();
    let line = |i: usize| text.line(i);

    let output = scroll_area(("reader", tab_id), scroll_to).show(ui, |ui| {
        let area = Area::new(ui, ui.id().with("code"), rows, gutter, width);
        area.point(ui, &mut state, line);
        area.read_keys(ui, &mut state, line);
        if !coloring.prepare(highlighter, &name, area.lines(), line) {
            ui.ctx().request_repaint();
        }
        area.paint(ui, &state, line, |i| {
            let marked = marked == Some(i + 1);
            Look {
                number: (i + 1).to_string(),
                number_color: if marked { theme::TEXT } else { theme::LINE_NUMBER },
                fill: if marked { theme::LINE_MARK } else { Color32::TRANSPARENT },
                colors: coloring.of(i),
                ..Default::default()
            }
        });
        if std::mem::take(&mut state.reveal) && area.response.dragged() {
            if let Some(selection) = state.selection {
                area.reveal(ui, area.cursor_rect(ui, selection.head, line));
            }
        }
        area.describe(ui, &state, false, line);
    });
    file.area = state;
    file.top_line = line_at_offset(output.state.offset.y);
}

/// Returns true when the text changed this frame.
pub fn show_editor(
    ui: &mut Ui,
    tab_id: u64,
    file: &mut FileTab,
    highlighter: &SyntaxHighlighter,
) -> bool {
    let id = Id::new(("editor", tab_id));
    if std::mem::take(&mut file.focus_editor) {
        ui.memory_mut(|m| m.request_focus(id));
    }

    // First the keys, so that everything below is about the new text.
    let focused = ui.memory(|m| m.has_focus(id));
    let mut changed = false;
    if focused {
        ui.memory_mut(|m| m.set_focus_lock_filter(id, editor::KEYS));
        if file.area.selection.is_none() {
            // Start at the first visible line instead of the end of the file.
            let line = (file.top_line - 1).min(file.text().line_count() - 1);
            file.area.selection = Some(Selection::at(Place { line, byte: 0 }));
        }
        changed = editor::read_keys(ui, id, file);
    } else {
        file.history.stop_composing();
    }

    let rows = file.text().line_count();
    let gutter = gutter_width(ui, rows);
    let width = file.text().columns() as f32 * cell_width(ui);
    let name = file.rel_path.clone();
    let mut state = std::mem::take(&mut file.area);
    let scroll_to = file.scroll_to_line.take();
    let (text, coloring) = file.text_and_coloring();
    let line = |i: usize| text.line(i);

    let output = scroll_area(("editor_scroll", tab_id), scroll_to).show(ui, |ui| {
        let area = Area::new(ui, id, rows, gutter, width).with_cursor();
        area.point(ui, &mut state, line);
        if !coloring.prepare(highlighter, &name, area.lines(), line) {
            ui.ctx().request_repaint();
        }
        let current = state.selection.map(|s| s.head.line);
        let selection = state.selection;
        if !focused {
            // Like other text fields, which only show it while they are in use.
            state.selection = None;
        }
        area.paint(ui, &state, line, |i| Look {
            number: (i + 1).to_string(),
            number_color: match current == Some(i) {
                true => theme::TEXT,
                false => theme::LINE_NUMBER,
            },
            colors: coloring.of(i),
            ..Default::default()
        });
        state.selection = selection;
        if area.response.hovered() {
            ui.output_mut(|o| o.mutable_text_under_cursor = true);
        }
        if let Some(selection) = selection.filter(|_| focused) {
            let cursor = area.cursor_rect(ui, selection.head, line);
            if std::mem::take(&mut state.reveal) {
                area.reveal(ui, cursor);
            }
            area.paint_cursor(ui, &state, cursor);
            let rect = area.response.rect;
            ui.output_mut(|o| o.ime = Some(IMEOutput { rect, cursor_rect: cursor }));
        }
        area.describe(ui, &state, true, line);
    });
    file.area = state;
    file.top_line = line_at_offset(output.state.offset.y);
    changed
}

/// How a diff is shown right now.
pub struct DiffView {
    offset: Vec2,
    /// Scroll to the first change the next time the diff is shown.
    pub jump_to_change: bool,
    old_colors: Coloring,
    new_colors: Coloring,
    /// The changed words of a pair of lines, for pairs that were on screen lately.
    words: HashMap<(usize, usize), [Vec<Range<usize>>; 2]>,
    /// Selected text in the old and the new version, or in the inline view.
    areas: [AreaState; 3],
}

impl Default for DiffView {
    fn default() -> Self {
        Self {
            offset: Vec2::ZERO,
            jump_to_change: true,
            old_colors: Coloring::default(),
            new_colors: Coloring::default(),
            words: HashMap::new(),
            areas: Default::default(),
        }
    }
}

impl DiffView {
    /// Has to be called when the diff is another one than before.
    pub fn forget_colors(&mut self) {
        *self = Self {
            offset: self.offset,
            jump_to_change: self.jump_to_change,
            ..Self::default()
        };
    }

    fn prepare(
        &mut self,
        ui: &Ui,
        diff: &ComputedDiff,
        highlighter: &SyntaxHighlighter,
        old: impl Iterator<Item = usize>,
        new: impl Iterator<Item = usize>,
        pairs: impl Iterator<Item = (usize, usize)>,
    ) {
        for (text, coloring, lines) in [
            (&diff.old, &mut self.old_colors, range_of(old)),
            (&diff.new, &mut self.new_colors, range_of(new)),
        ] {
            if !coloring.prepare(highlighter, &diff.title, lines, |i| shown(text.line(i))) {
                ui.ctx().request_repaint();
            }
        }
        if self.words.len() > 1000 {
            self.words.clear();
        }
        for (old, new) in pairs {
            let words = self.words.entry((old, new));
            words.or_insert_with(|| diff.changed_words(old, new));
        }
    }

    fn look(&self, side: Side, line: Option<usize>, pair: Option<(usize, usize)>) -> Look<'_> {
        let changed = pair.and_then(|pair| self.words.get(&pair));
        let words = changed.map(|words| words[side as usize].clone());
        let (coloring, word_fill) = match side {
            Side::Old => (&self.old_colors, theme::DIFF_REM_WORD),
            Side::New => (&self.new_colors, theme::DIFF_ADD_WORD),
        };
        Look {
            number: line.map(|l| (l + 1).to_string()).unwrap_or_default(),
            number_color: theme::LINE_NUMBER,
            colors: line.map_or(&[], |line| coloring.of(line)),
            words: words.unwrap_or_default(),
            word_fill,
            ..Default::default()
        }
    }
}

#[derive(Clone, Copy)]
enum Side {
    Old,
    New,
}

/// From the first to the last of some lines that are in order.
fn range_of(mut lines: impl Iterator<Item = usize>) -> Range<usize> {
    let first = lines.next();
    let last = lines.last().or(first);
    first.zip(last).map_or(0..0, |(first, last)| first..last + 1)
}

fn diff_colors(kind: Option<LineKind>) -> (Color32, Option<(&'static str, Color32)>) {
    match kind {
        Some(LineKind::Added) => (theme::DIFF_ADD, Some(("+", theme::GIT_ADDED))),
        Some(LineKind::Removed) => (theme::DIFF_REM, Some(("−", theme::GIT_DELETED))),
        Some(LineKind::Context) => (Color32::TRANSPARENT, None),
        None => (theme::DIFF_EMPTY, None),
    }
}

/// The two halves of a side-by-side diff, with a one pixel divider between them.
fn split_panes(rect: Rect) -> [Rect; 2] {
    let mid = rect.center().x.floor();
    [
        Rect::from_min_max(rect.min, pos2(mid, rect.bottom())),
        Rect::from_min_max(pos2(mid + 1.0, rect.top()), rect.max),
    ]
}

pub fn show_diff(
    ui: &mut Ui,
    diff: &ComputedDiff,
    highlighter: &SyntaxHighlighter,
    mode: DiffViewMode,
    view: &mut DiffView,
) {
    if std::mem::take(&mut view.jump_to_change) {
        let (split, inline) = diff.first_change();
        let first = match mode {
            DiffViewMode::SideBySide => split,
            DiffViewMode::Inline => inline,
        };
        view.offset = vec2(0.0, offset_for_line(first + 1));
    }

    match mode {
        DiffViewMode::SideBySide => show_split(ui, diff, highlighter, view),
        DiffViewMode::Inline => show_inline(ui, diff, highlighter, view),
    }
}

fn code_width(ui: &Ui, diff: &ComputedDiff) -> f32 {
    diff.old.columns().max(diff.new.columns()) as f32 * cell_width(ui)
}

fn line_or_nothing(text: &Text, line: Option<usize>) -> &str {
    line.map_or("", |line| shown(text.line(line)))
}

/// Each side is its own clipped scroll area. They share one scroll position, so
/// a long line can never push the other side out of place.
fn show_split(
    ui: &mut Ui,
    diff: &ComputedDiff,
    highlighter: &SyntaxHighlighter,
    view: &mut DiffView,
) {
    let rect = ui.available_rect_before_wrap();
    let max_line = diff.old.written_lines().max(diff.new.written_lines());
    let gutter = gutter_width(ui, max_line);
    let width = code_width(ui, diff);
    let shared = view.offset;

    for (side, pane) in [Side::Old, Side::New].into_iter().zip(split_panes(rect)) {
        let mut pane_ui = ui.new_child(
            UiBuilder::new()
                .id_salt(("diff_side", side as usize))
                .max_rect(pane)
                .layout(Layout::top_down(Align::LEFT)),
        );
        pane_ui.set_clip_rect(pane.intersect(ui.clip_rect()));

        let line = |row: usize| match side {
            Side::Old => line_or_nothing(&diff.old, diff.split_row(row).left),
            Side::New => line_or_nothing(&diff.new, diff.split_row(row).right),
        };
        let mut state = std::mem::take(&mut view.areas[side as usize]);
        let area = scroll_area("diff_pane", None).scroll_offset(shared);
        let output = area.show(&mut pane_ui, |ui| {
            let area = Area::new(ui, ui.id().with("code"), diff.split_rows(), gutter, width);
            area.point(ui, &mut state, line);
            area.read_keys(ui, &mut state, line);
            let rows = || area.lines().map(|row| diff.split_row(row));
            let pairs = rows().filter(|row| row.changed);
            view.prepare(
                ui,
                diff,
                highlighter,
                rows().filter_map(|row| row.left),
                rows().filter_map(|row| row.right),
                pairs.filter_map(|row| row.left.zip(row.right)),
            );
            area.paint(ui, &state, line, |i| {
                let row = diff.split_row(i);
                let (line, kind) = match side {
                    Side::Old => (row.left, LineKind::Removed),
                    Side::New => (row.right, LineKind::Added),
                };
                let kind = if row.changed { kind } else { LineKind::Context };
                let (fill, marker) = diff_colors(line.map(|_| kind));
                let pair = row.left.zip(row.right).filter(|_| row.changed);
                Look {
                    fill,
                    marker,
                    ..view.look(side, line, pair)
                }
            });
            if std::mem::take(&mut state.reveal) && area.response.dragged() {
                if let Some(selection) = state.selection {
                    area.reveal(ui, area.cursor_rect(ui, selection.head, line));
                }
            }
            area.describe(ui, &state, false, line);
        });
        view.areas[side as usize] = state;
        if output.state.offset != shared {
            view.offset = output.state.offset;
            ui.ctx().request_repaint();
        }
    }

    let divider = split_panes(rect)[0].right() + 0.5;
    ui.painter()
        .vline(divider, rect.y_range(), theme::stroke(1.0, theme::BORDER));
    ui.allocate_rect(rect, Sense::hover());
}

fn show_inline(
    ui: &mut Ui,
    diff: &ComputedDiff,
    highlighter: &SyntaxHighlighter,
    view: &mut DiffView,
) {
    let max_line = diff.old.written_lines().max(diff.new.written_lines());
    let digits = max_line.to_string().len().max(3);
    let gutter = (digits * 2 + 1) as f32 * cell_width(ui) + 16.0 + GUTTER_GAP;
    let width = code_width(ui, diff);
    let number = |n: Option<usize>| n.map(|n| (n + 1).to_string()).unwrap_or_default();
    let line = |row: usize| {
        let row = diff.inline_row(row);
        match row.new_line {
            Some(_) => line_or_nothing(&diff.new, row.new_line),
            None => line_or_nothing(&diff.old, row.old_line),
        }
    };

    let mut state = std::mem::take(&mut view.areas[2]);
    let area = scroll_area("diff_inline", None).scroll_offset(view.offset);
    let output = area.show(ui, |ui| {
        let area = Area::new(ui, ui.id().with("code"), diff.inline_rows(), gutter, width);
        area.point(ui, &mut state, line);
        area.read_keys(ui, &mut state, line);
        let rows = || area.lines().map(|row| diff.inline_row(row));
        view.prepare(
            ui,
            diff,
            highlighter,
            rows().filter(|r| r.new_line.is_none()).filter_map(|r| r.old_line),
            rows().filter_map(|r| r.new_line),
            rows().filter_map(|r| diff.pair(r)),
        );
        area.paint(ui, &state, line, |i| {
            let row = diff.inline_row(i);
            let (fill, marker) = diff_colors(Some(row.kind));
            let (side, line) = match row.new_line {
                Some(_) => (Side::New, row.new_line),
                None => (Side::Old, row.old_line),
            };
            Look {
                number: format!(
                    "{:>digits$} {:>digits$}",
                    number(row.old_line),
                    number(row.new_line)
                ),
                fill,
                marker,
                ..view.look(side, line, diff.pair(row))
            }
        });
        if std::mem::take(&mut state.reveal) && area.response.dragged() {
            if let Some(selection) = state.selection {
                area.reveal(ui, area.cursor_rect(ui, selection.head, line));
            }
        }
        area.describe(ui, &state, false, line);
    });
    view.areas[2] = state;
    view.offset = output.state.offset;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::compute_diff;
    use eframe::egui::{self, epaint::ClippedShape, Pos2, Shape};

    const SCREEN: Vec2 = Vec2::new(800.0, 400.0);

    fn paint_split(old: &str, new: &str) -> Vec<ClippedShape> {
        paint_split_as("a.txt", old, new)
    }

    fn paint_split_as(name: &str, old: &str, new: &str) -> Vec<ClippedShape> {
        let highlighter = SyntaxHighlighter::default();
        let diff = compute_diff(name, "", old, new);
        let mut view = DiffView::default();
        let ctx = egui::Context::default();
        theme::apply(&ctx);
        let mut shapes = Vec::new();
        // The first pass only measures; the later ones are what the user sees.
        for _ in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, SCREEN)),
                ..Default::default()
            };
            shapes = ctx
                .run(input, |ctx| {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::none())
                        .show(ctx, |ui| {
                            show_diff(ui, &diff, &highlighter, DiffViewMode::SideBySide, &mut view);
                        });
                })
                .shapes;
        }
        shapes
    }

    fn texts<'a>(shapes: &'a [ClippedShape], needle: &str) -> Vec<(f32, &'a ClippedShape)> {
        shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Text(t) if t.galley.text().contains(needle) => Some((t.pos.x, s)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn long_left_line_does_not_push_the_right_side() {
        let long = format!("LEFT {}\n", "x".repeat(400));
        let shapes = paint_split(&format!("same\n{long}"), "same\nRIGHT\n");
        let [left_pane, right_pane] = split_panes(Rect::from_min_size(Pos2::ZERO, SCREEN));

        let same = texts(&shapes, "same");
        assert_eq!(same.len(), 2, "the unchanged line shows on both sides");
        let right_column = same.iter().map(|(x, _)| *x).fold(0.0, f32::max);
        assert!(right_column > right_pane.left());

        let right = texts(&shapes, "RIGHT");
        assert_eq!(right.len(), 1);
        assert_eq!(
            right[0].0, right_column,
            "right side must stay in its column"
        );

        let left = texts(&shapes, "LEFT");
        assert_eq!(left.len(), 1);
        assert!(
            left[0].1.clip_rect.right() <= left_pane.right(),
            "left side must not paint over the right side"
        );
    }

    #[test]
    fn emphasis_keeps_text_and_marks_only_the_changed_word() {
        let shapes = paint_split_as("a.rs", "let size = 10;\n", "let size = 25;\n");
        let new = texts(&shapes, "let size = 25;");
        let [(_, shape)] = new[..] else {
            panic!("the new line shows once");
        };
        let Shape::Text(text) = &shape.shape else {
            unreachable!();
        };
        let job = &text.galley.job;
        assert_eq!(job.text, "let size = 25;");
        let marked: String = job
            .sections
            .iter()
            .filter(|s| s.format.background == theme::DIFF_ADD_WORD)
            .map(|s| &job.text[s.byte_range.clone()])
            .collect();
        assert!(marked.contains("25"), "marked: {marked:?}");
        assert!(!marked.contains("let"), "marked: {marked:?}");
    }
}
