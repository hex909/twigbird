//! Colors for code.
//!
//! What a line looks like can depend on every line before it, such as the start of a comment.
//! Working all of it out when a file opens takes seconds for a big file, and keeping it takes a
//! hundred times the size of the file. So a [`Coloring`] works out only the lines in sight.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;
use std::time::{Duration, Instant};

use eframe::egui::Color32;
use syntect::highlighting::{
    Color, HighlightIterator, HighlightState, Highlighter, Style, StyleModifier, Theme, ThemeItem,
    ThemeSettings,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

/// What the parser knows is kept at most this often, to go on from there later.
const STOP_LINES: usize = 64;
const STOP_BYTES: usize = 4096;
/// Longer lines stay plain. They are data or packed code, and take too long.
const MAX_LINE: usize = 5_000;
/// How long a frame may spend on lines that are not in sight, and on those that are.
const READ_AHEAD: Duration = Duration::from_millis(8);
/// (Without optimizations, everything takes much longer.)
const IN_SIGHT: Duration = Duration::from_millis(if cfg!(debug_assertions) { 2000 } else { 40 });
/// Colors are kept for this many lines around the ones in sight.
const NEARBY: usize = 200;
/// What reading a language needs is made on first use and takes about half a megabyte. Past this
/// many languages, it starts over.
const MOST_LANGUAGES: usize = 4;

/// Scope selectors and their colors, close to VS Code's "Dark+". When several
/// match, the most specific one wins.
const SYNTAX_COLORS: &[(&str, u32)] = &[
    ("comment, punctuation.definition.comment", 0x6A9955),
    ("string, punctuation.definition.string", 0xCE9178),
    ("string.regexp", 0xD16969),
    ("constant.character.escape", 0xD7BA7D),
    ("constant.numeric", 0xB5CEA8),
    ("constant.language, constant.other", 0x569CD6),
    ("keyword, storage, storage.type, storage.modifier", 0x569CD6),
    ("keyword.control", 0xC586C0),
    ("keyword.operator", 0xD4D4D4),
    ("entity.name.function, support.function, variable.function, support.macro", 0xDCDCAA),
    ("entity.name.type, entity.name.class, entity.name.struct, entity.name.enum", 0x4EC9B0),
    ("entity.name.trait, entity.name.impl, entity.name.module, entity.name.namespace", 0x4EC9B0),
    ("entity.other.inherited-class, support.type, support.class", 0x4EC9B0),
    ("variable.language", 0x569CD6),
    ("variable.parameter, variable.other.member", 0x9CDCFE),
    ("entity.name.tag", 0x569CD6),
    ("entity.other.attribute-name, support.type.property-name", 0x9CDCFE),
    ("markup.heading, entity.name.section", 0x569CD6),
    ("markup.raw", 0xCE9178),
    ("markup.underline.link", 0x4FC1FF),
    ("invalid", 0xF44747),
];

fn dark_theme() -> Theme {
    let color = |hex: u32| Color {
        r: (hex >> 16) as u8,
        g: (hex >> 8) as u8,
        b: hex as u8,
        a: 255,
    };
    Theme {
        name: Some("Twigbird Dark".to_string()),
        author: None,
        settings: ThemeSettings {
            foreground: Some(color(0xD4D4D4)),
            ..Default::default()
        },
        scopes: SYNTAX_COLORS
            .iter()
            .map(|(scopes, hex)| ThemeItem {
                scope: scopes.parse().expect("built-in scope selectors are valid"),
                style: StyleModifier {
                    foreground: Some(color(*hex)),
                    ..Default::default()
                },
            })
            .collect(),
    }
}

#[derive(Clone)]
pub struct SyntaxHighlighter {
    pub syntax_set: SyntaxSet,
    pub theme: Theme,
    /// The languages in use since the start or the last time it started over.
    used: HashSet<String>,
}

impl Default for SyntaxHighlighter {
    fn default() -> Self {
        let syntax_set = SyntaxSet::load_defaults_newlines();
        Self {
            syntax_set,
            theme: dark_theme(),
            used: HashSet::new(),
        }
    }
}

impl SyntaxHighlighter {
    /// To call before showing a file, so that languages from earlier don't stay in memory.
    pub fn switch_to(&mut self, path: &str) {
        let name = self.language_name(path);
        if self.used.contains(name) {
            return;
        }
        let name = name.to_owned();
        if self.used.len() >= MOST_LANGUAGES {
            self.used.clear();
            // Everything a `Coloring` knows stays right: the definitions are the same ones again.
            self.syntax_set = SyntaxSet::new();
            self.syntax_set = SyntaxSet::load_defaults_newlines();
        }
        self.used.insert(name);
    }

    /// Human-readable language name, for the status bar.
    pub fn language_name(&self, path_or_name: &str) -> &str {
        &self.find_syntax(path_or_name).name
    }

    pub fn find_syntax(&self, path_or_name: &str) -> &SyntaxReference {
        let p = Path::new(path_or_name);
        if let Some(ext) = p.extension().and_then(|e| e.to_str()) {
            if let Some(syn) = self.syntax_set.find_syntax_by_extension(ext) {
                return syn;
            }
        }
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            if let Some(syn) = self.syntax_set.find_syntax_by_token(name) {
                return syn;
            }
        }
        self.syntax_set.find_syntax_plain_text()
    }
}

fn syntect_color(style: Style) -> Color32 {
    let fg = style.foreground;
    Color32::from_rgba_unmultiplied(fg.r, fg.g, fg.b, fg.a)
}

/// The colors of one line: up to which byte each one goes.
pub type Colors = [(u32, Color32)];

/// Works out the colors of one text, for the lines in sight.
#[derive(Default)]
pub struct Coloring {
    /// What the parser knew at some of the lines, from the first line to as far as it got.
    stops: Vec<Parser>,
    /// Where it stopped last time.
    parser: Option<Parser>,
    ready: HashMap<usize, Box<Colors>>,
    /// Colors that ignore the lines far above. Shown until the parser got here.
    guesses: HashMap<usize, Box<Colors>>,
}

/// What is known before reading line `line`.
#[derive(Clone)]
struct Parser {
    line: usize,
    /// Bytes read since the last stop.
    read: usize,
    state: ParseState,
    scopes: ScopeStack,
}

impl Coloring {
    /// The colors of a line, or nothing if they are not known.
    pub fn of(&self, line: usize) -> &Colors {
        let known = self.ready.get(&line).or_else(|| self.guesses.get(&line));
        known.map_or(&[], |colors| colors)
    }

    /// Works out the colors of `lines`. `name` is the name of the file and `line` returns its
    /// lines. False means that the colors are not final yet and this has to be called again.
    pub fn prepare<'a>(
        &mut self,
        highlighter: &SyntaxHighlighter,
        name: &str,
        lines: Range<usize>,
        line: impl Fn(usize) -> &'a str,
    ) -> bool {
        let missing = |known: &HashMap<_, _>| lines.clone().find(|l| !known.contains_key(l));
        let Some(first) = missing(&self.ready) else {
            return true;
        };
        if self.read_to(first, highlighter, name, &lines, &line) {
            self.guesses.clear();
            if self.ready.len() > lines.len() + 4 * NEARBY {
                let near = lines.start.saturating_sub(NEARBY)..lines.end + NEARBY;
                self.ready.retain(|line, _| near.contains(line));
            }
            return true;
        }

        if missing(&self.guesses).is_some() {
            self.guesses.clear();
            let mut parser = Parser::new(highlighter, name);
            parser.line = lines.start.saturating_sub(STOP_LINES);
            let guesses = &mut self.guesses;
            parser.color(highlighter, lines.end, &line, |parser, _, colors| {
                guesses.insert(parser.line, colors);
            });
        }
        false
    }

    fn read_to<'a>(
        &mut self,
        first: usize,
        highlighter: &SyntaxHighlighter,
        name: &str,
        lines: &Range<usize>,
        line: &impl Fn(usize) -> &'a str,
    ) -> bool {
        if self.stops.is_empty() {
            self.stops.push(Parser::new(highlighter, name));
        }
        let stop = &self.stops[self.stops.partition_point(|stop| stop.line <= first) - 1];
        let mut parser = match self.parser.take() {
            Some(last) if (stop.line..=first).contains(&last.line) => last,
            _ => stop.clone(),
        };

        // Far above the lines in sight, only what the parser knows counts.
        let start = Instant::now();
        while parser.line + NEARBY < lines.start {
            if start.elapsed() > READ_AHEAD {
                self.parser = Some(parser);
                return false;
            }
            parser.skip(highlighter, line(parser.line));
            remember(&mut self.stops, &mut parser, None);
        }

        let Self { stops, ready, .. } = self;
        let done = parser.color(highlighter, lines.end, line, |parser, scopes, colors| {
            ready.insert(parser.line - 1, colors);
            remember(stops, parser, Some(scopes));
        });
        self.parser = Some(parser);
        done
    }

    /// The text changed from this line on.
    pub fn changed_from(&mut self, line: usize) {
        let known = self.stops.partition_point(|stop| stop.line <= line);
        self.stops.truncate(known);
        self.parser = self.parser.take().filter(|parser| parser.line <= line);
        self.ready.retain(|ready, _| *ready < line);
        self.guesses.clear();
    }
}

/// Keeps what the parser knows, if it got further than ever and far enough from the last stop.
fn remember(stops: &mut Vec<Parser>, parser: &mut Parser, scopes: Option<&ScopeStack>) {
    let last = stops.last().map_or(0, |stop| stop.line);
    if parser.line >= last + STOP_LINES && parser.read >= STOP_BYTES {
        parser.read = 0;
        if let Some(scopes) = scopes {
            parser.scopes = scopes.clone();
        }
        stops.push(parser.clone());
    }
}

impl Parser {
    fn new(highlighter: &SyntaxHighlighter, name: &str) -> Self {
        Self {
            line: 0,
            read: 0,
            state: ParseState::new(highlighter.find_syntax(name)),
            scopes: ScopeStack::new(),
        }
    }

    /// Reads one line without working out its colors.
    fn skip(&mut self, highlighter: &SyntaxHighlighter, line: &str) {
        self.line += 1;
        self.read += line.len();
        if line.len() <= MAX_LINE {
            let line = format!("{line}\n");
            let changes = self.state.parse_line(&line, &highlighter.syntax_set);
            for (_, change) in changes.iter().flatten() {
                // Fails only for definitions that close more than they opened.
                let _ = self.scopes.apply(change);
            }
        }
    }

    /// Hands the colors of every line before `end` to `done`. Returns false if that took too
    /// long.
    fn color<'a>(
        &mut self,
        highlighter: &SyntaxHighlighter,
        end: usize,
        line: &impl Fn(usize) -> &'a str,
        mut done: impl FnMut(&mut Self, &ScopeStack, Box<Colors>),
    ) -> bool {
        let start = Instant::now();
        let theme = Highlighter::new(&highlighter.theme);
        let mut styles = HighlightState::new(&theme, self.scopes.clone());
        while self.line < end && start.elapsed() < IN_SIGHT {
            let text = line(self.line);
            self.line += 1;
            self.read += text.len();
            let mut colors: Vec<(u32, Color32)> = Vec::new();
            if text.len() <= MAX_LINE {
                // The definitions expect the line break.
                let text = format!("{text}\n");
                let changes = self.state.parse_line(&text, &highlighter.syntax_set);
                let changes = changes.unwrap_or_default();
                let mut at = 0;
                for (style, part) in HighlightIterator::new(&mut styles, &changes, &text, &theme) {
                    at += part.len() as u32;
                    let color = syntect_color(style);
                    match colors.last_mut() {
                        Some(last) if last.1 == color => last.0 = at,
                        _ => colors.push((at, color)),
                    }
                }
            }
            done(self, &styles.path, colors.into());
        }
        self.scopes = styles.path;
        self.line >= end
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn colors_from_the_top(highlighter: &SyntaxHighlighter, lines: &[String]) -> Vec<Box<Colors>> {
        let mut parser = Parser::new(highlighter, "a.rs");
        let mut all = Vec::new();
        while !parser.color(highlighter, lines.len(), &|i| &lines[i], |_, _, colors| {
            all.push(colors)
        }) {}
        all
    }

    fn code() -> Vec<String> {
        let mut lines: Vec<String> = (0..3000)
            .map(|i| match i % 5 {
                0 => format!("fn f{i}(a: u32) -> String {{ // {i}"),
                1 => format!("    let text = \"a \\n {i}\";"),
                4 => "}".to_owned(),
                _ => format!("    call(text, {i}, 'x');"),
            })
            .collect();
        lines[1200] = "/* a long comment".into();
        lines[1900] = "until here */".into();
        lines
    }

    /// Shows `lines` the way a view does, one frame after the other.
    fn show(
        coloring: &mut Coloring,
        highlighter: &SyntaxHighlighter,
        text: &[String],
        lines: Range<usize>,
    ) {
        while !coloring.prepare(highlighter, "a.rs", lines.clone(), |i| &text[i]) {}
    }

    #[test]
    fn colors_are_the_same_in_any_order() {
        let mut highlighter = SyntaxHighlighter::default();
        let mut text = code();
        let expected = colors_from_the_top(&highlighter, &text);
        let mut coloring = Coloring::default();
        for top in [0, 30, 2900, 1500, 1460, 1210, 1190, 700, 1880, 2950, 0] {
            show(&mut coloring, &highlighter, &text, top..top + 50);
            for i in top..top + 50 {
                assert_eq!(coloring.of(i), &*expected[i], "line {i} from {top}");
            }
        }
        assert!(coloring.ready.len() < 2000 && coloring.stops.len() < 60);

        // Takes the comment away, which changes the lines after it.
        text[1200] = "call();".into();
        coloring.changed_from(1200);
        let expected = colors_from_the_top(&highlighter, &text);
        for top in [1170, 1500, 100, 2000] {
            // Other files in between, until it forgets all languages.
            for name in ["a.py", "a.c", "a.html", "a.css", "a.js", "a.rs"] {
                highlighter.switch_to(name);
                assert!(highlighter.used.len() <= MOST_LANGUAGES);
            }
            show(&mut coloring, &highlighter, &text, top..top + 50);
            for i in top..top + 50 {
                assert_eq!(coloring.of(i), &*expected[i], "line {i} from {top}");
            }
        }
    }

    #[test]
    fn guesses_until_the_parser_got_there() {
        let highlighter = SyntaxHighlighter::default();
        let text: Vec<String> = code().iter().cycle().take(60_000).cloned().collect();
        let mut coloring = Coloring::default();
        let lines = 59_940..59_990;
        assert!(!coloring.prepare(&highlighter, "a.rs", lines.clone(), |i| &text[i]));
        assert!(lines.clone().all(|i| !coloring.of(i).is_empty()));
        assert!(coloring.ready.is_empty());
        show(&mut coloring, &highlighter, &text, lines.clone());
        assert!(coloring.guesses.is_empty());
        assert!(lines.clone().all(|i| coloring.ready.contains_key(&i)));
    }

    #[test]
    fn long_lines_stay_plain() {
        let highlighter = SyntaxHighlighter::default();
        let text = ["let a = 1;".to_owned(), "x".repeat(MAX_LINE + 1), "let b;".to_owned()];
        let mut coloring = Coloring::default();
        show(&mut coloring, &highlighter, &text, 0..3);
        assert!(coloring.of(0).len() > 1);
        assert_eq!(coloring.of(1), &[]);
        assert!(coloring.of(2).len() > 1);
    }
}
