//! Editing: what the keys do, and undoing it.
//!
//! The keys work like in egui's own text fields. Those lay out the whole text at once and keep
//! copies of all of it, which takes a gigabyte for a file of a few megabytes.

use std::collections::VecDeque;
use std::ops::Range;

use eframe::egui::os::OperatingSystem;
use eframe::egui::{Event, EventFilter, Id, ImeEvent, Key, Modifiers, Ui};

use crate::code_area::{asked_selection, copy, is_mac_ctrl, Ruler, Selection};
use crate::tabs::FileTab;
use crate::text::{Place, Text};

/// Undo steps may take this much memory. The latest one is always kept.
const MAX_HISTORY: usize = 1024 * 1024;
/// Typing goes on in the same undo step after a pause of up to this many seconds,
const PAUSE: f64 = 1.0;
/// and until the step got this old.
const MAX_AGE: f64 = 30.0;
const TAB_SIZE: usize = 4;

/// One change of the text, with everything it takes to go back.
#[derive(Debug, Clone, PartialEq)]
struct Step {
    at: usize,
    removed: String,
    added: String,
    before: Selection,
    after: Selection,
}

impl Step {
    fn memory(&self) -> usize {
        self.removed.capacity() + self.added.capacity() + size_of::<Self>()
    }

    /// Adds a change to this step, if it goes on where this one ended.
    fn extend(&mut self, next: &Step) -> bool {
        let end = self.at + self.added.len();
        let next_end = next.at + next.removed.len();
        if next.at >= self.at && next_end <= end {
            let range = next.at - self.at..next_end - self.at;
            self.added.replace_range(range, &next.added);
        } else if self.added.is_empty() && next.added.is_empty() && next_end == self.at {
            self.removed.insert_str(0, &next.removed);
            self.at = next.at;
        } else if self.added.is_empty() && next.added.is_empty() && next.at == self.at {
            self.removed.push_str(&next.removed);
        } else {
            return false;
        }
        self.after = next.after;
        true
    }
}

#[derive(Debug, Default)]
pub struct History {
    undo: VecDeque<Step>,
    redo: Vec<Step>,
    /// When the latest step began and when it was last changed.
    began: f64,
    changed: f64,
    /// Text that is still being composed, with an input method for example.
    composing: Option<Range<usize>>,
}

impl History {
    pub fn memory(&self) -> usize {
        self.undo.iter().chain(&self.redo).map(Step::memory).sum()
    }

    /// Forgets the oldest steps until the rest takes no more than `most` bytes.
    pub fn shrink(&mut self, most: usize) {
        self.composing = None;
        let mut memory = self.memory();
        while memory > most {
            let oldest = match self.undo.pop_front() {
                Some(step) => step,
                None if self.redo.is_empty() => break,
                None => self.redo.remove(0),
            };
            memory -= oldest.memory();
        }
    }

    /// The editor is no longer in use, so nothing is being composed.
    pub fn stop_composing(&mut self) {
        self.composing = None;
    }

    fn add(&mut self, step: Step, now: f64) {
        self.redo.clear();
        let goes_on = now - self.changed < PAUSE && now - self.began < MAX_AGE;
        let last = self.undo.back_mut();
        self.changed = now;
        if last.is_some_and(|last| (goes_on || self.composing.is_some()) && last.extend(&step)) {
            return;
        }
        self.began = now;
        self.undo.push_back(step);
        let mut memory = self.memory();
        while memory > MAX_HISTORY && self.undo.len() > 1 {
            memory -= self.undo.pop_front().map_or(0, |step| step.memory());
        }
    }
}

/// The keys that belong to the editor instead of moving to another part of the window.
pub const KEYS: EventFilter = EventFilter {
    tab: true,
    horizontal_arrows: true,
    vertical_arrows: true,
    escape: false,
};

/// Does what the keys of this frame say. True if the text changed.
pub fn read_keys(ui: &Ui, id: Id, file: &mut FileTab) -> bool {
    let mut events = ui.input(|i| i.filtered_events(&KEYS));
    let mut editing = Editing {
        ui,
        now: ui.input(|i| i.time),
        file,
        changed: false,
    };
    let starts = |event: &Event| matches!(event, Event::Ime(ImeEvent::Preedit(_)));
    if editing.file.history.composing.is_some() || events.iter().any(starts) {
        // The input method uses these keys itself.
        events.retain(|event| !is_for_input_method(event));
        events.sort_by_key(|event| !matches!(event, Event::Ime(_)));
    }
    for event in &events {
        match asked_selection(id, event, editing.file.text()) {
            Some(selection) => editing.select(selection),
            None => editing.event(event),
        }
    }
    editing.changed
}

fn is_for_input_method(event: &Event) -> bool {
    use Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp, Backspace};
    match event {
        Event::Key { repeat: true, .. } => true,
        Event::Key { key, .. } => {
            matches!(
                key,
                Backspace | ArrowUp | ArrowDown | ArrowLeft | ArrowRight
            )
        }
        _ => false,
    }
}

struct Editing<'a> {
    ui: &'a Ui,
    now: f64,
    file: &'a mut FileTab,
    changed: bool,
}

impl Editing<'_> {
    fn text(&self) -> &Text {
        self.file.text()
    }

    fn selection(&self) -> Selection {
        self.file.area.selection.unwrap_or_default()
    }

    fn select(&mut self, selection: Selection) {
        self.file.area.select(selection);
        self.file.area.moved_at = self.now;
    }

    /// The selected bytes.
    fn selected(&self) -> Range<usize> {
        let Range { start, end } = self.selection().sorted();
        self.text().byte(start)..self.text().byte(end)
    }

    /// Replaces a part of the text and puts the cursor behind the new part.
    fn put(&mut self, range: Range<usize>, with: &str) {
        let end = range.start + with.len();
        self.put_and_select(range, with, end..end);
    }

    fn put_and_select(&mut self, range: Range<usize>, with: &str, select: Range<usize>) {
        if range.is_empty() && with.is_empty() {
            return;
        }
        let removed = self.text().as_str()[range.clone()].to_owned();
        let before = self.selection();
        let at = range.start;
        if !self.file.replace(range, with) {
            return;
        }
        let after = Selection {
            anchor: self.text().place(select.start),
            head: self.text().place(select.end),
        };
        let step = Step {
            at,
            removed,
            added: with.to_owned(),
            before,
            after,
        };
        self.file.history.add(step, self.now);
        self.changed = true;
        self.file.area.reveal = true;
        self.select(after);
    }

    fn undo(&mut self) {
        let Some(step) = self.file.history.undo.pop_back() else {
            return;
        };
        // Going back is always allowed, even if the text gets long.
        self.file
            .replace(step.at..step.at + step.added.len(), &step.removed);
        self.select(step.before);
        self.file.history.redo.push(step);
        self.after_undo();
    }

    fn redo(&mut self) {
        let Some(step) = self.file.history.redo.pop() else {
            return;
        };
        self.file
            .replace(step.at..step.at + step.removed.len(), &step.added);
        self.select(step.after);
        self.file.history.undo.push_back(step);
        self.after_undo();
    }

    fn after_undo(&mut self) {
        // What is typed next is a step of its own.
        self.file.history.changed = f64::NEG_INFINITY;
        self.file.area.reveal = true;
        self.changed = true;
    }

    fn event(&mut self, event: &Event) {
        match event {
            Event::Copy => self.copy(),
            Event::Cut => {
                self.copy();
                self.put(self.selected(), "");
            }
            Event::Paste(text) => self.insert(text),
            // Enter has a key event too.
            Event::Text(text) if text != "\n" && text != "\r" => self.insert(text),
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => self.key(*key, *modifiers),
            Event::Ime(event) => self.compose(event),
            _ => {}
        }
    }

    fn copy(&self) {
        let selection = self.selection();
        if !selection.is_empty() {
            let text = copy(selection, &|line| self.text().line(line));
            self.ui.ctx().copy_text(text);
        }
    }

    fn insert(&mut self, text: &str) {
        if !text.is_empty() {
            self.put(self.selected(), text);
        }
    }

    fn key(&mut self, key: Key, modifiers: Modifiers) {
        let command = modifiers.command;
        match key {
            Key::A if command => {
                let end = self.text().place(self.text().len());
                self.file.area.selection = Some(Selection {
                    anchor: Place::default(),
                    head: end,
                });
            }
            Key::Z if command && modifiers.shift => self.redo(),
            Key::Z if command => self.undo(),
            Key::Y if command => self.redo(),
            Key::Tab if modifiers.shift => self.outdent(),
            Key::Tab => self.insert("\t"),
            Key::Enter if !command && !modifiers.ctrl => self.put(self.selected(), "\n"),

            Key::Backspace if modifiers.mac_cmd => self.delete(Self::line_start),
            Key::Backspace if modifiers.alt || modifiers.ctrl => self.delete(previous_word),
            Key::Backspace => self.delete(previous_char),
            Key::Delete if modifiers.shift && self.ui.ctx().os() == OperatingSystem::Windows => {}
            Key::Delete if modifiers.mac_cmd => self.delete(Self::line_end),
            Key::Delete if modifiers.alt || modifiers.ctrl => self.delete(next_word),
            Key::Delete => self.delete(next_char),
            Key::H if modifiers.ctrl => self.delete(previous_char),
            Key::K if modifiers.ctrl => self.delete(Self::line_end),
            Key::U if modifiers.ctrl => self.delete(Self::line_start),
            Key::W if modifiers.ctrl => self.delete(previous_word),
            _ => self.go(key, modifiers),
        }
    }

    /// Deletes the selection, or else everything up to where `to` leads.
    fn delete(&mut self, to: impl Fn(&Text, usize) -> usize) {
        let mut range = self.selected();
        if range.is_empty() {
            let to = to(self.text(), range.start);
            range = range.start.min(to)..range.end.max(to);
        }
        self.put(range, "");
    }

    /// Where the line starts. At its start, the character before it.
    fn line_start(text: &Text, at: usize) -> usize {
        match text.line_range(text.line_at(at)).start {
            start if start == at => previous_char(text, at),
            start => start,
        }
    }

    fn line_end(text: &Text, at: usize) -> usize {
        match text.line_range(text.line_at(at)).end {
            end if end == at => next_char(text, at),
            end => end,
        }
    }

    /// Takes one indentation away from every selected line.
    fn outdent(&mut self) {
        let selection = self.selection();
        let Range { start, end } = selection.sorted();
        let lines =
            self.text().byte(Place { byte: 0, ..start })..self.text().line_range(end.line).end;
        let mut cuts = Vec::new();
        let old = &self.text().as_str()[lines.clone()];
        let new: Vec<&str> = old
            .split('\n')
            .map(|line| {
                let spaces = line
                    .bytes()
                    .take(TAB_SIZE)
                    .take_while(|b| *b == b' ')
                    .count();
                let cut = if line.starts_with('\t') { 1 } else { spaces };
                cuts.push(cut);
                &line[cut..]
            })
            .collect();
        let new = new.join("\n");
        if new.len() == old.len() {
            return;
        }
        let moved = |place: Place| Place {
            byte: place.byte.saturating_sub(cuts[place.line - start.line]),
            ..place
        };
        let after = Selection {
            anchor: moved(selection.anchor),
            head: moved(selection.head),
        };
        let at = lines.start;
        self.put_and_select(lines, &new, at..at);
        self.select(after);
        if let Some(step) = self.file.history.undo.back_mut() {
            step.after = after;
        }
    }

    fn go(&mut self, key: Key, modifiers: Modifiers) {
        let Modifiers {
            alt, ctrl, shift, ..
        } = modifiers;
        let text = self.text();
        let selection = self.selection();
        let head = text.byte(selection.head);
        let line = text.line_range(selection.head.line);
        let by_word = alt || ctrl;
        let selected = self.selected();
        // Without Shift, an arrow key only takes the selection away.
        let collapses = !selection.is_empty() && !shift && !by_word && !modifiers.mac_cmd;

        let ctrl_key = is_mac_ctrl(self.ui, &modifiers);
        let mut goal = None;
        let to = match key {
            // The Mac uses these itself, to switch between spaces for example.
            Key::ArrowLeft
            | Key::ArrowRight
            | Key::ArrowUp
            | Key::ArrowDown
            | Key::Home
            | Key::End
                if ctrl_key =>
            {
                head
            }
            Key::ArrowLeft if collapses => selected.start,
            Key::ArrowRight if collapses => selected.end,
            Key::ArrowLeft if by_word => previous_word(text, head),
            Key::ArrowRight if by_word => next_word(text, head),
            Key::ArrowLeft if modifiers.mac_cmd => line.start,
            Key::ArrowRight if modifiers.mac_cmd => line.end,
            Key::ArrowLeft => previous_char(text, head),
            Key::ArrowRight => next_char(text, head),
            Key::ArrowUp if modifiers.command => 0,
            Key::ArrowDown if modifiers.command => text.len(),
            Key::Home if ctrl => 0,
            Key::End if ctrl => text.len(),
            Key::Home => line.start,
            Key::End => line.end,
            Key::P if ctrl_key => self.other_line(false, &mut goal),
            Key::N if ctrl_key => self.other_line(true, &mut goal),
            Key::ArrowUp => self.other_line(false, &mut goal),
            Key::ArrowDown => self.other_line(true, &mut goal),
            Key::B if ctrl_key => previous_char(text, head),
            Key::F if ctrl_key => next_char(text, head),
            Key::A if ctrl_key => line.start,
            Key::E if ctrl_key => line.end,
            _ => return,
        };
        let head = text.place(to);
        self.file.area.reveal = true;
        self.select(Selection {
            anchor: if shift { selection.anchor } else { head },
            head,
        });
        self.file.area.goal = goal;
    }

    /// The place above or below the cursor. `goal` gets how far to the right it should be, so
    /// that a short line on the way doesn't matter.
    fn other_line(&self, below: bool, goal: &mut Option<f32>) -> usize {
        let text = self.text();
        let head = self.selection().head;
        self.ui.fonts(|fonts| {
            let ruler = Ruler::new(fonts);
            let current = || ruler.width(&text.line(head.line)[..head.byte]);
            let x = self.file.area.goal.unwrap_or_else(current);
            *goal = Some(x);
            let line = match below {
                true if head.line + 1 < text.line_count() => head.line + 1,
                false if head.line > 0 => head.line - 1,
                true => return text.len(),
                false => return 0,
            };
            let byte = ruler.nearest(text.line(line), x);
            text.byte(Place { line, byte })
        })
    }

    /// Text from an input method. While it is composed, it is selected and gets replaced.
    fn compose(&mut self, event: &ImeEvent) {
        let composing = self.file.history.composing.clone();
        match event {
            ImeEvent::Preedit(text) if text != "\n" && text != "\r" => {
                let range = composing.unwrap_or_else(|| self.selected());
                let new = range.start..range.start + text.len();
                self.file.history.composing = Some(new.clone());
                if self.text().as_str()[range.clone()] != **text {
                    self.put_and_select(range, text, new);
                }
            }
            ImeEvent::Commit(text) if text != "\n" && text != "\r" => {
                self.put(composing.unwrap_or_else(|| self.selected()), text);
                self.file.history.composing = None;
            }
            ImeEvent::Disabled => {
                // What was not finished goes away.
                if let Some(range) = composing.filter(|range| *range == self.selected()) {
                    self.put(range, "");
                }
                self.file.history.composing = None;
            }
            _ => {}
        }
    }
}

fn previous_char(text: &Text, at: usize) -> usize {
    let before = text.as_str()[..at].chars().next_back();
    at - before.map_or(0, char::len_utf8)
}

fn next_char(text: &Text, at: usize) -> usize {
    let after = text.as_str()[at..].chars().next();
    at + after.map_or(0, char::len_utf8)
}

fn previous_word(text: &Text, at: usize) -> usize {
    at - to_word_end(text.as_str()[..at].chars().rev())
}

fn next_word(text: &Text, at: usize) -> usize {
    at + to_word_end(text.as_str()[at..].chars())
}

/// One character, and then on for as long as they are of one kind.
fn to_word_end(mut chars: impl Iterator<Item = char>) -> usize {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let first = chars.next().map_or(0, char::len_utf8);
    let mut chars = chars.peekable();
    let kind = chars.peek().copied().map(is_word);
    let rest = chars.take_while(|c| Some(is_word(*c)) == kind);
    first + rest.map(char::len_utf8).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{code_view, highlight::SyntaxHighlighter, theme};
    use eframe::egui::{
        self, pos2, text::LayoutJob, vec2, CentralPanel, Context, Frame, Pos2, RawInput, Rect,
        TextEdit,
    };
    use std::fs;

    /// A window with nothing but a file being edited.
    struct Window {
        ctx: Context,
        file: FileTab,
        highlighter: SyntaxHighlighter,
        time: f64,
        copied: String,
        _dir: tempfile::TempDir,
    }

    fn input(time: f64, modifiers: Modifiers, events: Vec<Event>) -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 400.0))),
            time: Some(time),
            modifiers,
            events,
            ..Default::default()
        }
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    impl Window {
        fn new(text: &str) -> Self {
            let dir = tempfile::TempDir::new().unwrap();
            fs::write(dir.path().join("a.rs"), text).unwrap();
            let mut file = FileTab::load(dir.path(), "a.rs");
            file.toggle_edit();
            let ctx = Context::default();
            ctx.set_os(egui::os::OperatingSystem::Mac);
            theme::apply(&ctx);
            let mut window = Self {
                ctx,
                file,
                highlighter: SyntaxHighlighter::default(),
                time: 0.0,
                copied: String::new(),
                _dir: dir,
            };
            window.frame(Modifiers::NONE, vec![]);
            window.frame(Modifiers::NONE, vec![]);
            window
        }

        fn frame(&mut self, modifiers: Modifiers, events: Vec<Event>) {
            let input = input(self.time, modifiers, events);
            self.time += 0.01;
            let output = self.ctx.run(input, |ctx| {
                CentralPanel::default()
                    .frame(Frame::none())
                    .show(ctx, |ui| {
                        code_view::show_editor(ui, 1, &mut self.file, &self.highlighter);
                    });
            });
            if !output.platform_output.copied_text.is_empty() {
                self.copied = output.platform_output.copied_text;
            }
        }

        fn press(&mut self, pressed: Key, modifiers: Modifiers) {
            self.frame(modifiers, vec![key(pressed, modifiers)]);
        }

        fn write(&mut self, text: &str) {
            for c in text.chars() {
                self.frame(Modifiers::NONE, vec![Event::Text(c.into())]);
            }
        }

        fn text(&self) -> &str {
            self.file.text().as_str()
        }

        /// The fixed and the moving end of the selection, counted in characters.
        fn selection(&self) -> (usize, usize) {
            let text = self.file.text();
            let count = |place| text.as_str()[..text.byte(place)].chars().count();
            let selection = self.file.area.selection.unwrap();
            (count(selection.anchor), count(selection.head))
        }

        fn select(&mut self, anchor: usize, head: usize) {
            let text = self.file.text();
            let selection = Selection {
                anchor: text.place(anchor),
                head: text.place(head),
            };
            self.file.area.select(selection);
        }
    }

    const CMD: Modifiers = Modifiers {
        alt: false,
        ctrl: false,
        shift: false,
        mac_cmd: true,
        command: true,
    };

    /// Presses the same keys in egui's own text field and in this one.
    #[test]
    fn keys_do_the_same_as_in_other_text_fields() {
        const KEYS: [Key; 19] = [
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::ArrowLeft,
            Key::ArrowRight,
            Key::ArrowUp,
            Key::ArrowDown,
            Key::Home,
            Key::End,
            Key::Backspace,
            Key::Delete,
            Key::Enter,
            Key::Tab,
            Key::H,
            Key::K,
            Key::U,
            Key::W,
            Key::B,
            Key::F,
            Key::E,
        ];
        let start = "fn main() {\n\tlet größe = 1;\n\n    ok(größe, \"日本\");\n}\nlast one";
        let mut mine = Window::new(start);
        let mut theirs = start.to_owned();
        let ctx = Context::default();
        ctx.set_os(egui::os::OperatingSystem::Mac);
        theme::apply(&ctx);
        let id = Id::new("theirs");

        let mut seed = 1u32;
        let mut random = |below: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % below
        };
        let run_theirs = |theirs: &mut String, step: usize, modifiers, events| {
            let mut cursor = None;
            let _ = ctx.run(input(step as f64, modifiers, events), |ctx| {
                CentralPanel::default().show(ctx, |ui| {
                    ui.memory_mut(|m| m.request_focus(id));
                    let mut layouter = |ui: &Ui, text: &str, _: f32| {
                        let format = theme::code_format(theme::TEXT);
                        let job = LayoutJob::single_section(text.into(), format);
                        ui.fonts(|f| f.layout_job(job))
                    };
                    let field = TextEdit::multiline(theirs).id(id).code_editor();
                    cursor = field.layouter(&mut layouter).show(ui).cursor_range;
                });
            });
            cursor
        };
        // Both start at the beginning.
        for events in [vec![], vec![], vec![key(Key::ArrowUp, CMD)], vec![]] {
            run_theirs(&mut theirs, 0, CMD, events);
        }
        for step in 0..4000 {
            let mut modifiers = Modifiers {
                shift: random(3) == 0,
                ..Default::default()
            };
            match random(6) {
                0 => modifiers.alt = true,
                1 => modifiers.ctrl = true,
                2 => modifiers = modifiers | CMD,
                _ => {}
            }
            let event = match random(5) {
                // Enough text to do something with.
                _ if theirs.len() < 60 => {
                    modifiers = CMD;
                    Event::Paste(start.into())
                }
                0 => {
                    modifiers = Modifiers::NONE;
                    Event::Text(["a", "_", " ", "ö", "本", "\t"][random(6)].into())
                }
                1 if random(3) == 0 => {
                    modifiers = CMD;
                    Event::Paste(["one\ntwo", "x", "\n", "let ä = 2;\n"][random(4)].into())
                }
                1 if random(3) == 0 => {
                    modifiers = CMD;
                    Event::Cut
                }
                _ => key(KEYS[random(KEYS.len())], modifiers),
            };
            // These are better here: up and down remember where they came from, Shift+Tab does
            // not delete what is selected, and the other keys that delete do that and no more.
            let (anchor, head) = mine.selection();
            let skip = match event {
                Event::Key { key: Key::Tab, .. } => modifiers.shift,
                Event::Key { key, .. } if matches!(key, Key::H | Key::K | Key::U) => anchor != head,
                Event::Key { key, .. } if matches!(key, Key::Backspace | Key::Delete) => {
                    anchor != head && modifiers.mac_cmd
                }
                _ => false,
            };
            if skip {
                continue;
            }
            mine.file.area.goal = None;
            let before = (theirs.clone(), mine.selection());
            let mut cursor = None;
            for events in [vec![event.clone()], vec![]] {
                mine.frame(modifiers, events.clone());
                cursor = run_theirs(&mut theirs, step, modifiers, events);
            }
            let cursor = cursor.unwrap();
            assert!(
                mine.text() == theirs,
                "{step} {event:?} in {before:?}:\n{:?}\n{theirs:?}",
                mine.text()
            );
            let expected = (cursor.secondary.ccursor.index, cursor.primary.ccursor.index);
            // Up and down can land one character apart, as they look at different edges.
            let vertical = matches!(
                event,
                Event::Key {
                    key: Key::ArrowUp | Key::ArrowDown,
                    ..
                }
            );
            if !vertical || mine.selection() == expected {
                assert_eq!(mine.selection(), expected, "{step} {event:?} in {before:?}");
                continue;
            }
            let end = |line: usize| {
                theirs
                    .split_inclusive('\n')
                    .take(line)
                    .map(|l| l.chars().count())
                    .sum::<usize>()
            };
            let line_of = |at: usize| {
                (0..)
                    .find(|&i| end(i + 1) > at || end(i + 1) == theirs.chars().count())
                    .unwrap()
            };
            assert_eq!(
                line_of(mine.selection().1),
                line_of(expected.1),
                "{step} {event:?} in {before:?}"
            );
            // Go on from the same place.
            let bytes = |chars: usize| {
                theirs
                    .char_indices()
                    .nth(chars)
                    .map_or(theirs.len(), |(i, _)| i)
            };
            mine.select(bytes(expected.0), bytes(expected.1));
        }
    }

    #[test]
    fn undo_goes_back_step_by_step_and_redo_forward() {
        let mut window = Window::new("one\ntwo\n");
        window.write("abc ");
        window.time += 5.0;
        window.write("def");
        window.press(Key::Backspace, Modifiers::NONE);
        assert_eq!(window.text(), "abc deone\ntwo\n");
        window.time += 5.0;
        window.press(Key::A, CMD);
        window.press(Key::Backspace, Modifiers::NONE);
        assert_eq!(window.text(), "");

        let all = ["abc deone\ntwo\n", "abc one\ntwo\n", "one\ntwo\n"];
        for text in all {
            window.press(Key::Z, CMD);
            assert_eq!(window.text(), text);
        }
        assert!(!window.file.is_dirty());
        window.press(Key::Z, CMD);
        assert_eq!(window.text(), all[2]);
        let shift_cmd = CMD | Modifiers::SHIFT;
        for text in [all[1], all[0], ""] {
            window.press(Key::Z, shift_cmd);
            assert_eq!(window.text(), text);
        }
        // Something new, so there is nothing to redo any more.
        window.press(Key::Z, CMD);
        window.write("x");
        window.press(Key::Z, shift_cmd);
        assert_eq!(window.text(), "x");
        window.press(Key::Z, CMD);
        assert_eq!(window.text(), all[0]);
        assert_eq!(window.selection(), (0, all[0].len()));
    }

    #[test]
    fn random_edits_can_all_be_undone() {
        let start = "one\n\ttwo\n    three\nfour ö\n".repeat(3);
        let mut window = Window::new(&start);
        let mut seed = 5u32;
        let mut random = |below: usize| {
            seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
            (seed >> 16) as usize % below
        };
        for _ in 0..1500 {
            let shift = [Modifiers::NONE, Modifiers::SHIFT][random(2)];
            match random(8) {
                0 | 1 => window.write(["a", "\t", "本"][random(3)]),
                2 => window.press(Key::Backspace, Modifiers::NONE),
                3 => window.press(Key::Delete, Modifiers::ALT),
                4 => window.press(Key::Tab, shift),
                5 => window.press(Key::Enter, Modifiers::NONE),
                _ => window.press(
                    [Key::ArrowUp, Key::ArrowDown, Key::ArrowLeft][random(3)],
                    shift,
                ),
            }
            window.time += [0.0, 2.0][random(2)];
        }
        let end = window.text().to_owned();
        while !window.file.history.undo.is_empty() {
            window.press(Key::Z, CMD);
        }
        assert_eq!(window.text(), start);
        while !window.file.history.redo.is_empty() {
            window.press(Key::Y, CMD);
        }
        assert_eq!(window.text(), end);
    }

    #[test]
    fn shift_tab_takes_indentation_from_every_selected_line() {
        let mut window = Window::new("\ta\n      b\n  c\nd\n");
        window.select(1, 14);
        window.press(Key::Tab, Modifiers::SHIFT);
        assert_eq!(window.text(), "a\n  b\nc\nd\n");
        assert_eq!(window.selection(), (0, 7));
        window.press(Key::Z, CMD);
        assert_eq!(window.text(), "\ta\n      b\n  c\nd\n");
        assert_eq!(window.selection(), (1, 14));
    }

    #[test]
    fn composed_text_is_one_step_and_can_be_given_up() {
        let ime = |event| vec![Event::Ime(event)];
        let mut window = Window::new("ab");
        window.press(Key::ArrowRight, Modifiers::NONE);
        window.frame(Modifiers::NONE, ime(ImeEvent::Enabled));
        for part in ["n", "に", "にh"] {
            window.frame(Modifiers::NONE, ime(ImeEvent::Preedit(part.into())));
            // The input method deletes in its own text.
            window.press(Key::Backspace, Modifiers::NONE);
        }
        assert_eq!(window.text(), "aにhb");
        window.frame(Modifiers::NONE, ime(ImeEvent::Commit("日本".into())));
        window.frame(Modifiers::NONE, ime(ImeEvent::Disabled));
        assert_eq!((window.text(), window.selection()), ("a日本b", (3, 3)));
        window.press(Key::Z, CMD);
        assert_eq!(window.text(), "ab");

        window.select(0, 2);
        window.frame(Modifiers::NONE, ime(ImeEvent::Enabled));
        window.frame(Modifiers::NONE, ime(ImeEvent::Disabled));
        assert_eq!(window.text(), "ab", "nothing was composed");
        window.select(2, 2);
        window.frame(Modifiers::NONE, ime(ImeEvent::Preedit("x".into())));
        window.frame(Modifiers::NONE, ime(ImeEvent::Disabled));
        assert_eq!(window.text(), "ab");
        window.press(Key::Backspace, Modifiers::NONE);
        assert_eq!(window.text(), "a");
    }

    #[test]
    fn the_mouse_selects_and_copies() {
        let mut window = Window::new("let one = two;\nlast\n");
        let cell = window.ctx.fonts(|f| Ruler::new(f).width(" "));
        let gutter = 3.0
            * window
                .ctx
                .fonts(|f| f.glyph_width(&theme::code_font(), '0'))
            + 34.0;
        let at = |line: usize, column: f32| {
            pos2(
                gutter + column * cell,
                (line as f32 + 0.5) * theme::CODE_ROW,
            )
        };
        let button = |pos, pressed| Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        window.frame(Modifiers::NONE, vec![Event::PointerMoved(at(0, 4.2))]);
        window.frame(Modifiers::NONE, vec![button(at(0, 4.2), true)]);
        assert_eq!(window.selection(), (4, 4));
        window.frame(Modifiers::NONE, vec![Event::PointerMoved(at(1, 1.8))]);
        window.frame(Modifiers::NONE, vec![Event::Copy]);
        assert_eq!(window.selection(), (4, 17));
        assert_eq!(window.copied, "one = two;\nla");
        window.frame(Modifiers::NONE, vec![button(at(1, 1.8), false)]);

        window.time += 5.0;
        window.frame(Modifiers::NONE, vec![Event::PointerMoved(at(0, 5.0))]);
        for pressed in [true, false, true, false] {
            window.frame(Modifiers::NONE, vec![button(at(0, 5.0), pressed)]);
        }
        assert_eq!(window.selection(), (4, 7), "a double click selects a word");
        window.write("x");
        assert_eq!(window.text(), "let x = two;\nlast\n");
    }

    #[test]
    fn history_stays_small() {
        let mut window = Window::new("");
        let much = "x".repeat(300_000);
        for _ in 0..10 {
            window.time += 5.0;
            window.frame(Modifiers::NONE, vec![Event::Paste(much.clone())]);
        }
        assert!(window.file.history.memory() <= MAX_HISTORY);
        window.press(Key::Z, CMD);
        assert_eq!(window.text().len(), 9 * much.len());
        window.file.history.shrink(1000);
        assert_eq!(window.file.history.memory(), 0);
    }
}
