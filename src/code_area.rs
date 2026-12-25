//! Lines of code on screen: finding the ones in sight, painting them and selecting text.
//!
//! Only what is in sight is laid out, also of a line that is much wider than the window. Laid
//! out text takes a hundred times the memory of the text itself.

use std::ops::Range;

use eframe::egui::{
    self,
    os::OperatingSystem,
    pos2,
    text::{CCursor, Fonts, LayoutJob},
    text_selection::{visuals, CursorRange},
    vec2, Color32, CursorIcon, Event, EventFilter, Id, Key, Painter, Pos2, Rangef, Rect, Response,
    Sense, Ui,
};

use crate::highlight::Colors;
use crate::text::{Place, Text};
use crate::theme;

/// Space between the line numbers and the code.
pub const GUTTER_GAP: f32 = 18.0;
/// Space after the longest line.
pub const END_GAP: f32 = 40.0;
/// Lines up to this many bytes are laid out as a whole.
const SHORT_LINE: usize = 300;

/// `head` is the end that moves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selection {
    pub anchor: Place,
    pub head: Place,
}

impl Selection {
    pub fn at(place: Place) -> Self {
        Self {
            anchor: place,
            head: place,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn sorted(&self) -> Range<Place> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// The selected bytes of a line, and whether the selection goes on in the next one.
    fn in_line(&self, line: usize, len: usize) -> Option<(Range<usize>, bool)> {
        let Range { start, end } = self.sorted();
        if self.is_empty() || line < start.line || line > end.line {
            return None;
        }
        let from = if line == start.line { start.byte } else { 0 };
        let goes_on = line < end.line;
        let to = if goes_on { len } else { end.byte };
        Some((from.min(len)..to.min(len), goes_on))
    }
}

/// What stays from one frame to the next.
#[derive(Debug, Default)]
pub struct AreaState {
    pub selection: Option<Selection>,
    /// When the cursor last moved, so it only starts to blink after a while.
    pub moved_at: f64,
    /// Bring the cursor into view.
    pub reveal: bool,
    /// How far to the right the cursor wants to be when it moves up and down.
    pub goal: Option<f32>,
}

impl AreaState {
    pub fn select(&mut self, selection: Selection) {
        self.reveal |= self.selection != Some(selection);
        self.selection = Some(selection);
        self.goal = None;
    }
}

/// Measures code the way egui lays it out: every character starts at a full pixel.
pub struct Ruler<'a> {
    fonts: &'a Fonts,
    pixels: f32,
    /// The width of every visible ASCII character.
    cell: f32,
}

impl<'a> Ruler<'a> {
    pub fn new(fonts: &'a Fonts) -> Self {
        let mut ruler = Self {
            fonts,
            pixels: fonts.pixels_per_point(),
            cell: 0.0,
        };
        ruler.cell = ruler.char(' ');
        ruler
    }

    fn char(&self, c: char) -> f32 {
        let width = self.fonts.glyph_width(&theme::code_font(), c);
        (width * self.pixels).round() / self.pixels
    }

    /// Cuts a line in parts, and measures each if it is plain ASCII. That makes a line of a
    /// megabyte quick to measure.
    fn parts<'t>(&self, line: &'t str) -> impl Iterator<Item = (&'t str, Option<f32>)> + '_
    where
        't: 'a,
    {
        let mut rest = line;
        std::iter::from_fn(move || {
            let mut end = rest.len().min(512);
            while !rest.is_char_boundary(end) {
                end += 1;
            }
            let (part, after) = rest.split_at(end);
            rest = after;
            let plain = part.bytes().all(|b| matches!(b, b' '..=b'~'));
            (!part.is_empty()).then(|| (part, plain.then_some(self.cell)))
        })
    }

    pub fn width(&self, text: &str) -> f32 {
        let mut x = 0.0;
        for (part, cell) in self.parts(text) {
            match cell {
                Some(cell) => x += part.len() as f64 * f64::from(cell),
                None => x += part.chars().map(|c| f64::from(self.char(c))).sum::<f64>(),
            }
        }
        x as f32
    }

    /// The character at `x`, or the end of the line, and where that starts.
    fn find(&self, line: &str, x: f32) -> (usize, f32) {
        let x = f64::from(x.max(0.0));
        let (mut byte, mut start) = (0, 0.0);
        for (part, cell) in self.parts(line) {
            if let Some(cell) = cell.map(f64::from) {
                let count = part.len().min(((x - start) / cell) as usize);
                byte += count;
                start += count as f64 * cell;
                if count < part.len() {
                    break;
                }
                continue;
            }
            for c in part.chars() {
                let width = f64::from(self.char(c));
                if start + width > x {
                    return (byte, start as f32);
                }
                byte += c.len_utf8();
                start += width;
            }
        }
        (byte, start as f32)
    }

    /// The gap between two characters that is nearest to `x`.
    pub fn nearest(&self, line: &str, x: f32) -> usize {
        let (byte, start) = self.find(line, x);
        match line[byte..].chars().next() {
            Some(c) if x >= start + self.char(c) / 2.0 => byte + c.len_utf8(),
            _ => byte,
        }
    }

    /// The part of a line to lay out, and where it starts.
    fn in_sight(&self, line: &str, sight: Rangef) -> (Range<usize>, f32) {
        if line.len() <= SHORT_LINE {
            return (0..line.len(), 0.0);
        }
        let (from, x) = self.find(line, sight.min);
        let (to, _) = self.find(line, sight.max);
        let last = line[to..].chars().next().map_or(0, char::len_utf8);
        (from..to + last, x)
    }
}

/// How a line looks, apart from its text.
#[derive(Default)]
pub struct Look<'a> {
    pub number: String,
    pub number_color: Color32,
    /// `+` or `-` in diffs.
    pub marker: Option<(&'static str, Color32)>,
    pub fill: Color32,
    pub colors: &'a Colors,
    /// The changed words of a line, in order.
    pub words: Vec<Range<usize>>,
    pub word_fill: Color32,
}

/// The place on screen for a list of lines, inside of a scroll area.
pub struct Area {
    pub response: Response,
    /// All lines, also those out of sight.
    rect: Rect,
    /// The part of the window they can be painted on.
    pane: Rect,
    gutter: f32,
    /// How far the code itself can be painted to the left.
    code_from: f32,
    pub rows: usize,
}

impl Area {
    /// `width` is the width of the longest line.
    pub fn new(ui: &mut Ui, id: Id, rows: usize, gutter: f32, width: f32) -> Self {
        let size = vec2(gutter + width + END_GAP, rows as f32 * theme::CODE_ROW);
        let (_, rect) = ui.allocate_space(size.max(ui.available_size()));
        let pane = ui.clip_rect();
        Self {
            response: ui.interact(rect.intersect(pane), id, Sense::click_and_drag()),
            rect,
            pane,
            gutter,
            code_from: pane.left() + gutter,
            rows,
        }
    }

    /// Leaves room for a cursor in front of the first character.
    pub fn with_cursor(mut self) -> Self {
        self.code_from -= 6.0;
        self
    }

    /// The lines in sight.
    pub fn lines(&self) -> Range<usize> {
        let line = |y: f32| ((y - self.rect.top()) / theme::CODE_ROW).max(0.0);
        let first = line(self.pane.top()).floor() as usize;
        let end = line(self.pane.bottom()).ceil() as usize;
        first.min(self.rows)..end.min(self.rows)
    }

    /// Where the code of a line starts.
    fn origin(&self, line: usize) -> Pos2 {
        let y = self.rect.top() + line as f32 * theme::CODE_ROW;
        pos2(self.rect.left() + self.gutter, y)
    }

    fn place_at<'t>(&self, ui: &Ui, pos: Pos2, line: &impl Fn(usize) -> &'t str) -> Place {
        let row = (pos.y - self.rect.top()) / theme::CODE_ROW;
        let last = self.rows.saturating_sub(1);
        if row < 0.0 {
            return Place::default();
        }
        if row as usize > last {
            return Place {
                line: last,
                byte: line(last).len(),
            };
        }
        let x = pos.x - self.origin(0).x;
        Place {
            line: row as usize,
            byte: ui.fonts(|f| Ruler::new(f).nearest(line(row as usize), x)),
        }
    }

    /// Selects with the mouse, the way egui's own text fields do.
    pub fn point<'t>(&self, ui: &Ui, state: &mut AreaState, line: impl Fn(usize) -> &'t str) {
        if self.response.hovered() {
            ui.ctx().set_cursor_icon(CursorIcon::Text);
        }
        let Some(pos) = ui.ctx().pointer_interact_pos() else {
            return;
        };
        let place = self.place_at(ui, pos, &line);
        let (pressed, shift, now) =
            ui.input(|i| (i.pointer.any_pressed(), i.modifiers.shift, i.time));
        let selection = if self.response.double_clicked() {
            let word = word_at(line(place.line), place.byte);
            select_in(place.line, word)
        } else if self.response.triple_clicked() {
            select_in(place.line, 0..line(place.line).len())
        } else if self.response.hovered() && pressed {
            match state.selection {
                Some(selection) if shift => Selection {
                    head: place,
                    ..selection
                },
                _ => Selection::at(place),
            }
        } else if ui.ctx().is_being_dragged(self.response.id) {
            Selection {
                anchor: state.selection.map_or(place, |s| s.anchor),
                head: place,
            }
        } else {
            return;
        };
        state.select(selection);
        state.moved_at = now;
        self.response.request_focus();
    }

    /// Paints the lines in sight.
    pub fn paint<'t, 'l>(
        &self,
        ui: &Ui,
        state: &AreaState,
        line: impl Fn(usize) -> &'t str,
        look: impl Fn(usize) -> Look<'l>,
    ) {
        let left = self.origin(0).x;
        let painter = ui.painter().with_clip_rect(self.pane);
        let code =
            painter.with_clip_rect(Rect::everything_right_of(self.code_from).intersect(self.pane));
        let sight = Rangef::new(self.code_from - left, self.pane.right() - left);

        for i in self.lines() {
            let look = look(i);
            let text = line(i);
            let origin = self.origin(i);
            if look.fill != Color32::TRANSPARENT {
                let row = Rangef::new(origin.y, origin.y + theme::CODE_ROW);
                let row = Rect::from_x_y_ranges(self.pane.x_range(), row);
                painter.rect_filled(row, 0.0, look.fill);
            }

            let (part, x) = ui.fonts(|f| Ruler::new(f).in_sight(text, sight));
            let mut job = lay_out(text, part.clone(), &look);
            let selected = state
                .selection
                .and_then(|selection| selection.in_line(i, text.len()));
            // With a line break, egui also paints a bit behind the end of the line.
            let break_too = selected.as_ref().is_some_and(|(_, goes_on)| *goes_on);
            if break_too && part.end == text.len() {
                job.append("\n", 0.0, theme::code_format(theme::TEXT));
            }
            if job.text.is_empty() {
                // Nothing to paint.
            } else {
                let mut galley = ui.fonts(|f| f.layout_job(job));
                if let Some((bytes, _)) = selected {
                    let chars = |byte: usize| {
                        let byte = byte.clamp(part.start, part.end);
                        text[part.start..byte].chars().count()
                    };
                    let to = chars(bytes.end) + usize::from(break_too && part.end == text.len());
                    let range = CursorRange::two(
                        galley.from_ccursor(CCursor::new(chars(bytes.start))),
                        galley.from_ccursor(CCursor::new(to)),
                    );
                    visuals::paint_text_selection(&mut galley, ui.visuals(), &range, None);
                }
                code.galley(origin + vec2(x, 0.0), galley, theme::TEXT);
            }

            let number_end = pos2(self.pane.left() + self.gutter - GUTTER_GAP, origin.y);
            paint_number(&painter, number_end, &look.number, look.number_color);
            if let Some((marker, color)) = look.marker {
                let cell = ui.fonts(|f| f.glyph_width(&theme::code_font(), '0'));
                let end = number_end + vec2((GUTTER_GAP + cell) / 2.0, 0.0);
                paint_number(&painter, end, marker, color);
            }
        }
    }

    /// Where the cursor is, and what to keep in view around it.
    pub fn cursor_rect<'t>(&self, ui: &Ui, at: Place, line: impl Fn(usize) -> &'t str) -> Rect {
        let x = ui.fonts(|f| Ruler::new(f).width(&line(at.line)[..at.byte]));
        let top = self.origin(at.line) + vec2(x, 0.0);
        Rect::from_min_size(top, vec2(0.0, theme::CODE_ROW)).expand(1.5)
    }

    pub fn reveal(&self, ui: &Ui, mut cursor: Rect) {
        cursor.min.x -= self.gutter;
        cursor.max.x += END_GAP;
        ui.scroll_to_rect(cursor, None);
    }

    pub fn paint_cursor(&self, ui: &Ui, state: &AreaState, cursor: Rect) {
        let (focused, now) = ui.input(|i| (i.focused, i.time));
        if focused {
            let clip = Rect::everything_right_of(self.code_from).intersect(self.pane);
            let painter = ui.painter().with_clip_rect(clip);
            visuals::paint_text_cursor(ui, &painter, cursor, now - state.moved_at);
        }
    }

    /// Selecting and copying for text that can't be edited.
    pub fn read_keys<'t>(&self, ui: &Ui, state: &mut AreaState, line: impl Fn(usize) -> &'t str) {
        if !self.response.has_focus() {
            state.selection = None;
            return;
        }
        // Otherwise the arrow keys would leave for another part of the window.
        let filter = EventFilter {
            horizontal_arrows: true,
            vertical_arrows: true,
            ..Default::default()
        };
        ui.memory_mut(|m| m.set_focus_lock_filter(self.response.id, filter));
        for event in ui.input(|i| i.filtered_events(&filter)) {
            match event {
                Event::Copy => {
                    let text = state.selection.map(|s| copy(s, &line)).unwrap_or_default();
                    if !text.is_empty() {
                        ui.ctx().copy_text(text);
                    }
                }
                Event::Key {
                    key: Key::A,
                    pressed: true,
                    modifiers,
                    ..
                } if modifiers.command && self.rows > 0 => {
                    state.selection = Some(Selection {
                        anchor: Place::default(),
                        head: Place {
                            line: self.rows - 1,
                            byte: line(self.rows - 1).len(),
                        },
                    });
                }
                _ => {}
            }
        }
    }

    /// Tells screen readers about the lines in sight.
    pub fn describe<'t>(
        &self,
        ui: &Ui,
        state: &AreaState,
        can_edit: bool,
        line: impl Fn(usize) -> &'t str,
    ) {
        use egui::accesskit::{Role, TextDirection, TextPosition, TextSelection};
        let id = self.response.id;
        let position = |place: Place| TextPosition {
            node: node_id(id.with(place.line)),
            character_index: line(place.line)[..place.byte].chars().count(),
        };
        let lines = self.lines();
        let known = ui.ctx().accesskit_node_builder(id, |node| {
            node.set_role(Role::MultilineTextInput);
            if !can_edit {
                node.set_read_only();
            }
            // Both ends have to be on lines that are described.
            let in_sight =
                |s: &Selection| lines.contains(&s.anchor.line) && lines.contains(&s.head.line);
            if let Some(selection) = state.selection.filter(in_sight) {
                node.set_text_selection(TextSelection {
                    anchor: position(selection.anchor),
                    focus: position(selection.head),
                });
            }
        });
        if known.is_none() {
            return;
        }
        ui.ctx().with_accessibility_parent(id, || {
            for i in lines.clone() {
                let text: String = line(i).chars().take(SHORT_LINE).collect();
                let origin = self.origin(i);
                let widths: Vec<f32> = ui.fonts(|f| {
                    let ruler = Ruler::new(f);
                    text.chars().map(|c| ruler.char(c)).collect()
                });
                let mut x = 0.0;
                let mut starts = Vec::with_capacity(widths.len() + 1);
                for width in &widths {
                    starts.push(x);
                    x += width;
                }
                ui.ctx().accesskit_node_builder(id.with(i), |node| {
                    node.set_role(Role::TextRun);
                    node.set_bounds(egui::accesskit::Rect {
                        x0: origin.x.into(),
                        y0: origin.y.into(),
                        x1: (origin.x + x).into(),
                        y1: (origin.y + theme::CODE_ROW).into(),
                    });
                    node.set_text_direction(TextDirection::LeftToRight);
                    let with_break = |mut values: Vec<f32>, last: f32| {
                        values.push(last);
                        values
                    };
                    let lengths = text.chars().map(|c| c.len_utf8() as u8);
                    node.set_character_lengths(lengths.chain([1]).collect::<Vec<u8>>());
                    node.set_character_positions(with_break(starts, x));
                    node.set_character_widths(with_break(widths, 0.0));
                    node.set_word_lengths(word_lengths(&text));
                    node.set_value(text + "\n");
                });
            }
        });
    }
}

fn node_id(id: Id) -> egui::accesskit::NodeId {
    egui::accesskit::NodeId(id.value())
}

/// The selection a screen reader asks for.
pub fn asked_selection(id: Id, event: &Event, text: &Text) -> Option<Selection> {
    use egui::accesskit::{Action, ActionData, ActionRequest, TextPosition};
    let Event::AccessKitActionRequest(ActionRequest {
        action: Action::SetTextSelection,
        target,
        data: Some(ActionData::SetTextSelection(selection)),
    }) = event
    else {
        return None;
    };
    if *target != node_id(id) {
        return None;
    }
    let place = |position: &TextPosition| {
        let is_it = |&i: &usize| node_id(id.with(i)) == position.node;
        let line = (0..text.line_count()).find(is_it)?;
        let mut chars = text.line(line).char_indices();
        let byte = chars.nth(position.character_index).map(|(byte, _)| byte);
        Some(Place {
            line,
            byte: byte.unwrap_or(text.line(line).len()),
        })
    };
    Some(Selection {
        anchor: place(&selection.anchor)?,
        head: place(&selection.focus)?,
    })
}

/// The lengths of the words in a line, each with the characters up to the next word.
fn word_lengths(text: &str) -> Vec<u8> {
    let mut lengths = vec![0u8];
    let mut after_word = false;
    for c in text.chars().chain(['\n']) {
        if is_word(c) && after_word {
            lengths.push(0);
        }
        after_word = !is_word(c);
        if let Some(length) = lengths.last_mut() {
            *length = length.saturating_add(1);
        }
    }
    lengths
}

/// A part of a line with its colors.
fn lay_out(text: &str, part: Range<usize>, look: &Look) -> LayoutJob {
    let mut job = LayoutJob::default();
    let mut at = part.start;
    while at < part.end {
        let next = look.colors.iter().find(|(end, _)| *end as usize > at);
        let (mut end, color) = next.map_or((part.end, theme::TEXT), |(end, c)| (*end as usize, *c));
        let mut format = theme::code_format(color);
        if let Some(word) = look.words.iter().find(|word| word.end > at) {
            if word.start <= at {
                format.background = look.word_fill;
                end = end.min(word.end);
            } else {
                end = end.min(word.start);
            }
        }
        end = end.min(part.end);
        // Colors of an older text could end inside of a character.
        while !text.is_char_boundary(end) {
            end += 1;
        }
        job.append(&text[at..end], 0.0, format);
        at = end;
    }
    job
}

/// Paints with the same line format as the code, so both share a baseline.
fn paint_number(painter: &Painter, right_top: Pos2, text: &str, color: Color32) {
    let job = LayoutJob::single_section(text.to_owned(), theme::code_format(color));
    let galley = painter.layout_job(job);
    painter.galley(right_top - vec2(galley.size().x, 0.0), galley, color);
}

pub fn copy<'t>(selection: Selection, line: &impl Fn(usize) -> &'t str) -> String {
    let Range { start, end } = selection.sorted();
    let mut text = String::new();
    for i in start.line..=end.line {
        let this = line(i);
        if let Some((bytes, goes_on)) = selection.in_line(i, this.len()) {
            text.push_str(&this[bytes]);
            if goes_on {
                text.push('\n');
            }
        }
    }
    text
}

fn select_in(line: usize, bytes: Range<usize>) -> Selection {
    Selection {
        anchor: Place {
            line,
            byte: bytes.start,
        },
        head: Place {
            line,
            byte: bytes.end,
        },
    }
}

pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The word next to a position, or else the characters between two words.
fn word_at(line: &str, byte: usize) -> Range<usize> {
    let (before, after) = line.split_at(byte);
    let wanted = [before.chars().next_back(), after.chars().next()]
        .into_iter()
        .flatten()
        .any(is_word);
    let start = before.trim_end_matches(|c| is_word(c) == wanted).len();
    let rest = after.trim_start_matches(|c| is_word(c) == wanted).len();
    start..line.len() - rest
}

/// Whether the key belongs to the Ctrl keys every Mac text field knows.
pub fn is_mac_ctrl(ui: &Ui, modifiers: &egui::Modifiers) -> bool {
    ui.ctx().os() == OperatingSystem::Mac && modifiers.ctrl && !modifiers.shift
}
