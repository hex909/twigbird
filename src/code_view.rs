//! Drawing of code: the read-only viewer, the editor and the diffs.

use std::hash::{DefaultHasher, Hash, Hasher};

use eframe::egui::{
    pos2,
    text::{CCursor, CCursorRange, LayoutJob},
    text_edit::TextEditState,
    vec2, Align, Color32, Id, Label, Layout, Margin, Painter, Pos2, Rect, ScrollArea, Sense,
    TextEdit, Ui, UiBuilder, Vec2,
};

use crate::diff::{ComputedDiff, DiffLine, DiffSegment, DiffViewMode, LineKind};
use crate::highlight::SyntaxHighlighter;
use crate::tabs::FileTab;
use crate::theme;

/// Space between the line numbers and the code.
const GUTTER_GAP: f32 = 18.0;
/// Rows kept visible above a line we jump to.
pub const JUMP_CONTEXT: usize = 4;

fn line_at_offset(y: f32) -> usize {
    (y / theme::CODE_ROW).round() as usize + 1
}

/// How many monospace cells a line needs, erring on the wide side.
pub fn columns(line: &str) -> usize {
    line.chars()
        .map(|c| match c {
            '\t' => 4,
            c if c.is_ascii() => 1,
            _ => 2,
        })
        .sum()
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

/// Paints with the same line format as the code, so both share a baseline.
fn paint_gutter(painter: &Painter, right_top: Pos2, text: &str, color: Color32) {
    let job = LayoutJob::single_section(text.to_owned(), theme::code_format(color));
    let galley = painter.layout_job(job);
    painter.galley(right_top - vec2(galley.size().x, 0.0), galley, color);
}

struct Row<'a> {
    gutter: &'a str,
    gutter_width: f32,
    gutter_color: Color32,
    /// `+` or `-` in diffs.
    marker: Option<(&'static str, Color32)>,
    fill: Color32,
    job: Option<&'a LayoutJob>,
}

/// One line of code. The line number stays put while the code scrolls sideways
/// under it, and nothing is ever painted outside the pane the row belongs to.
fn code_row(ui: &mut Ui, content_width: f32, row: Row<'_>) {
    let width = content_width.max(ui.available_width());
    let (rect, _) = ui.allocate_exact_size(vec2(width, theme::CODE_ROW), Sense::hover());
    let pane = ui.clip_rect();
    let visible = Rect::from_x_y_ranges(pane.x_range(), rect.y_range());

    if row.fill != Color32::TRANSPARENT {
        ui.painter().rect_filled(visible, 0.0, row.fill);
    }

    if let Some(job) = row.job {
        let code_rect =
            Rect::from_min_max(pos2(rect.left() + row.gutter_width, rect.top()), rect.max);
        let mut code = ui.new_child(
            UiBuilder::new()
                .max_rect(code_rect)
                .layout(Layout::left_to_right(Align::Center)),
        );
        code.set_clip_rect(
            pane.intersect(Rect::everything_right_of(pane.left() + row.gutter_width)),
        );
        code.add(Label::new(job.clone()).extend());
    }

    let number_end = pos2(
        visible.left() + row.gutter_width - GUTTER_GAP,
        visible.top(),
    );
    paint_gutter(ui.painter(), number_end, row.gutter, row.gutter_color);
    if let Some((marker, color)) = row.marker {
        let marker_end = number_end + vec2((GUTTER_GAP + cell_width(ui)) / 2.0, 0.0);
        paint_gutter(ui.painter(), marker_end, marker, color);
    }
}

pub fn show_reader(ui: &mut Ui, tab_id: u64, file: &mut FileTab) {
    let total = file.read_jobs.len().max(1);
    let gutter = gutter_width(ui, total);
    let width = gutter + file.max_columns as f32 * cell_width(ui) + 40.0;

    let mut area = ScrollArea::both()
        .id_salt(("reader", tab_id))
        .auto_shrink([false, false]);
    if let Some(line) = file.scroll_to_line.take() {
        area = area.vertical_scroll_offset(offset_for_line(line));
    }

    ui.spacing_mut().item_spacing = Vec2::ZERO;
    let output = area.show_rows(ui, theme::CODE_ROW, total, |ui, range| {
        for idx in range {
            let marked = file.highlight_line == Some(idx + 1);
            code_row(
                ui,
                width,
                Row {
                    gutter: &(idx + 1).to_string(),
                    gutter_width: gutter,
                    gutter_color: if marked {
                        theme::TEXT
                    } else {
                        theme::LINE_NUMBER
                    },
                    marker: None,
                    fill: if marked {
                        theme::LINE_MARK
                    } else {
                        Color32::TRANSPARENT
                    },
                    job: file.read_jobs.get(idx),
                },
            );
        }
    });
    file.top_line = line_at_offset(output.state.offset.y);
}

/// Returns true when the text changed this frame.
pub fn show_editor(
    ui: &mut Ui,
    tab_id: u64,
    file: &mut FileTab,
    highlighter: &SyntaxHighlighter,
) -> bool {
    let line_count = file.content.split('\n').count();
    let gutter = gutter_width(ui, line_count);
    let editor_id = Id::new(("editor", tab_id));

    let mut area = ScrollArea::both()
        .id_salt(("editor_scroll", tab_id))
        .auto_shrink([false, false]);
    if let Some(line) = file.scroll_to_line.take() {
        area = area.vertical_scroll_offset(offset_for_line(line));
    }

    if std::mem::take(&mut file.focus_editor) {
        // Start at the first visible line instead of the end of the file.
        let start: usize = file
            .content
            .split_inclusive('\n')
            .take(file.top_line - 1)
            .map(|l| l.chars().count())
            .sum();
        let mut state = TextEditState::load(ui.ctx(), editor_id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(CCursorRange::one(CCursor::new(start))));
        state.store(ui.ctx(), editor_id);
        ui.memory_mut(|m| m.request_focus(editor_id));
    }

    let mut changed = false;
    let scrolled = area.show(ui, |ui| {
        let FileTab {
            content,
            rel_path,
            edit_job,
            cursor,
            ..
        } = file;

        // Highlighting the whole buffer is slow, so only redo it when the text changed.
        let mut layouter = |ui: &Ui, text: &str, _wrap: f32| {
            let mut hasher = DefaultHasher::new();
            text.hash(&mut hasher);
            let key = hasher.finish();
            if edit_job.as_ref().map(|(k, _)| *k) != Some(key) {
                *edit_job = Some((key, highlighter.highlight_text_for_editor(rel_path, text)));
            }
            let job = edit_job
                .as_ref()
                .map(|(_, j)| j.clone())
                .unwrap_or_default();
            ui.fonts(|f| f.layout_job(job))
        };

        let output = TextEdit::multiline(content)
            .id(editor_id)
            .code_editor()
            .frame(false)
            .margin(Margin {
                left: gutter,
                right: 40.0,
                top: 0.0,
                bottom: 0.0,
            })
            .desired_width(ui.available_width())
            .min_size(ui.available_size())
            .layouter(&mut layouter)
            .show(ui);
        changed = output.response.changed();

        *cursor = output.cursor_range.map(|r| {
            let pos = r.primary.pcursor;
            (pos.paragraph + 1, pos.offset + 1)
        });

        // Line numbers, painted over the text that scrolls underneath them.
        let pane = ui.clip_rect();
        let strip = Rect::from_min_max(pane.min, pos2(pane.left() + gutter - 6.0, pane.bottom()));
        let painter = ui.painter();
        painter.rect_filled(strip, 0.0, theme::BG_EDITOR);
        let mut line = 1;
        let mut starts_line = true;
        for row in &output.galley.rows {
            let y = output.galley_pos.y + row.rect.top();
            if starts_line
                && y > pane.top() - theme::CODE_ROW
                && y < pane.bottom() + theme::CODE_ROW
            {
                let current = cursor.map(|(l, _)| l) == Some(line);
                paint_gutter(
                    painter,
                    pos2(pane.left() + gutter - GUTTER_GAP, y),
                    &line.to_string(),
                    if current {
                        theme::TEXT
                    } else {
                        theme::LINE_NUMBER
                    },
                );
            }
            starts_line = row.ends_with_newline;
            if starts_line {
                line += 1;
            }
        }
    });
    file.top_line = line_at_offset(scrolled.state.offset.y);
    changed
}

/// Everything needed to paint a diff, prepared off the UI thread.
pub struct DiffRender {
    left: Vec<LayoutJob>,
    right: Vec<LayoutJob>,
    inline: Vec<LayoutJob>,
    max_columns: usize,
    max_line: usize,
    first_split_change: usize,
    first_inline_change: usize,
}

pub struct DiffScroll {
    offset: Vec2,
    /// Scroll to the first change the next time the diff is shown.
    pub jump_to_change: bool,
}

impl Default for DiffScroll {
    fn default() -> Self {
        Self {
            offset: Vec2::ZERO,
            jump_to_change: true,
        }
    }
}

impl DiffRender {
    pub fn new(diff: &ComputedDiff, highlighter: &SyntaxHighlighter) -> Self {
        let side = |pick: fn(&crate::diff::SideBySideRow) -> Option<&DiffLine>| {
            let raw: Vec<String> = diff
                .side_by_side
                .iter()
                .map(|r| pick(r).map(|l| l.raw.clone()).unwrap_or_default())
                .collect();
            let jobs = highlighter.highlight_lines_to_jobs(&diff.title, &raw);
            diff.side_by_side
                .iter()
                .zip(jobs)
                .map(|(r, job)| match pick(r) {
                    Some(l) => emphasize(job, &l.segments, l.kind),
                    None => job,
                })
                .collect::<Vec<_>>()
        };
        let left = side(|r| r.left.as_ref());
        let right = side(|r| r.right.as_ref());

        let raw: Vec<String> = diff.inline.iter().map(|r| r.raw.clone()).collect();
        let inline = diff
            .inline
            .iter()
            .zip(highlighter.highlight_lines_to_jobs(&diff.title, &raw))
            .map(|(r, job)| emphasize(job, &r.segments, r.kind))
            .collect();

        let is_context = |l: &Option<DiffLine>| matches!(l, Some(l) if l.kind == LineKind::Context);
        Self {
            left,
            right,
            inline,
            max_columns: raw.iter().map(|l| columns(l)).max().unwrap_or(0),
            max_line: diff
                .inline
                .iter()
                .filter_map(|r| r.old_line.max(r.new_line))
                .max()
                .unwrap_or(1),
            first_split_change: diff
                .side_by_side
                .iter()
                .position(|r| !(is_context(&r.left) && is_context(&r.right)))
                .unwrap_or(0),
            first_inline_change: diff
                .inline
                .iter()
                .position(|r| r.kind != LineKind::Context)
                .unwrap_or(0),
        }
    }
}

/// Marks the changed words of a line while keeping its syntax colors.
fn emphasize(job: LayoutJob, segments: &[DiffSegment], kind: LineKind) -> LayoutJob {
    let background = match kind {
        LineKind::Added => theme::DIFF_ADD_WORD,
        LineKind::Removed => theme::DIFF_REM_WORD,
        LineKind::Context => return job,
    };
    if !segments.iter().any(|s| s.emphasized) {
        return job;
    }

    let mut marked = Vec::new();
    let mut at = 0;
    for seg in segments {
        let end = at + seg.text.len();
        if seg.emphasized {
            marked.push(at..end);
        }
        at = end;
    }

    let mut out = LayoutJob::default();
    for section in &job.sections {
        let range = section.byte_range.clone();
        let mut cuts = vec![range.start, range.end];
        for m in &marked {
            cuts.extend([m.start, m.end].into_iter().filter(|c| range.contains(c)));
        }
        cuts.sort_unstable();
        cuts.dedup();
        for pair in cuts.windows(2) {
            let Some(text) = job.text.get(pair[0]..pair[1]) else {
                // Not on a character boundary; keep the plain highlighting.
                return job;
            };
            let mut format = section.format.clone();
            if marked.iter().any(|m| m.contains(&pair[0])) {
                format.background = background;
            }
            out.append(text, 0.0, format);
        }
    }
    out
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
    render: &DiffRender,
    mode: DiffViewMode,
    scroll: &mut DiffScroll,
) {
    ui.spacing_mut().item_spacing = Vec2::ZERO;
    if std::mem::take(&mut scroll.jump_to_change) {
        let first = match mode {
            DiffViewMode::SideBySide => render.first_split_change,
            DiffViewMode::Inline => render.first_inline_change,
        };
        scroll.offset = vec2(0.0, offset_for_line(first + 1));
    }

    match mode {
        DiffViewMode::SideBySide => show_split(ui, diff, render, scroll),
        DiffViewMode::Inline => show_inline(ui, diff, render, scroll),
    }
}

/// Each side is its own clipped scroll area. They share one scroll position, so
/// a long line can never push the other side out of place.
fn show_split(ui: &mut Ui, diff: &ComputedDiff, render: &DiffRender, scroll: &mut DiffScroll) {
    let rect = ui.available_rect_before_wrap();
    let gutter = gutter_width(ui, render.max_line);
    let width = gutter + render.max_columns as f32 * cell_width(ui) + 40.0;
    let shared = scroll.offset;

    for (side, pane) in split_panes(rect).into_iter().enumerate() {
        let mut pane_ui = ui.new_child(
            UiBuilder::new()
                .id_salt(("diff_side", side))
                .max_rect(pane)
                .layout(Layout::top_down(Align::LEFT)),
        );
        pane_ui.set_clip_rect(pane.intersect(ui.clip_rect()));

        let output = ScrollArea::both()
            .id_salt("diff_pane")
            .auto_shrink([false, false])
            .scroll_offset(shared)
            .show_rows(
                &mut pane_ui,
                theme::CODE_ROW,
                diff.side_by_side.len(),
                |ui, range| {
                    for idx in range {
                        let row = &diff.side_by_side[idx];
                        let (line, jobs) = if side == 0 {
                            (row.left.as_ref(), &render.left)
                        } else {
                            (row.right.as_ref(), &render.right)
                        };
                        let (fill, marker) = diff_colors(line.map(|l| l.kind));
                        code_row(
                            ui,
                            width,
                            Row {
                                gutter: &line.map(|l| l.line_num.to_string()).unwrap_or_default(),
                                gutter_width: gutter,
                                gutter_color: theme::LINE_NUMBER,
                                marker,
                                fill,
                                job: line.and(jobs.get(idx)),
                            },
                        );
                    }
                },
            );
        if output.state.offset != shared {
            scroll.offset = output.state.offset;
            ui.ctx().request_repaint();
        }
    }

    let divider = split_panes(rect)[0].right() + 0.5;
    ui.painter()
        .vline(divider, rect.y_range(), theme::stroke(1.0, theme::BORDER));
    ui.allocate_rect(rect, Sense::hover());
}

fn show_inline(ui: &mut Ui, diff: &ComputedDiff, render: &DiffRender, scroll: &mut DiffScroll) {
    let digits = render.max_line.to_string().len().max(3);
    let gutter = (digits * 2 + 1) as f32 * cell_width(ui) + 16.0 + GUTTER_GAP;
    let width = gutter + render.max_columns as f32 * cell_width(ui) + 40.0;
    let number = |n: Option<usize>| n.map(|n| n.to_string()).unwrap_or_default();

    let output = ScrollArea::both()
        .id_salt("diff_inline")
        .auto_shrink([false, false])
        .scroll_offset(scroll.offset)
        .show_rows(ui, theme::CODE_ROW, diff.inline.len(), |ui, range| {
            for idx in range {
                let row = &diff.inline[idx];
                let (fill, marker) = diff_colors(Some(row.kind));
                code_row(
                    ui,
                    width,
                    Row {
                        gutter: &format!(
                            "{:>digits$} {:>digits$}",
                            number(row.old_line),
                            number(row.new_line)
                        ),
                        gutter_width: gutter,
                        gutter_color: theme::LINE_NUMBER,
                        marker,
                        fill,
                        job: render.inline.get(idx),
                    },
                );
            }
        });
    scroll.offset = output.state.offset;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diff::compute_diff;
    use eframe::egui::{self, epaint::ClippedShape, Shape};

    const SCREEN: Vec2 = Vec2::new(800.0, 400.0);

    fn paint_split(old: &str, new: &str) -> Vec<ClippedShape> {
        let highlighter = SyntaxHighlighter::default();
        let diff = compute_diff("a.txt", "", old, new);
        let render = DiffRender::new(&diff, &highlighter);
        let mut scroll = DiffScroll::default();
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
                            show_diff(ui, &diff, &render, DiffViewMode::SideBySide, &mut scroll);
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
        let highlighter = SyntaxHighlighter::default();
        let diff = compute_diff("a.rs", "", "let size = 10;\n", "let size = 25;\n");
        let render = DiffRender::new(&diff, &highlighter);
        let job = &render.right[0];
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
