use std::path::Path;

use eframe::egui::{self, Color32};
use syntect::easy::HighlightLines;
use syntect::highlighting::{Color, Style, StyleModifier, Theme, ThemeItem, ThemeSettings};
use syntect::parsing::{SyntaxReference, SyntaxSet};

use crate::theme;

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
        name: Some("GitScope Dark".to_string()),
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

pub struct SyntaxHighlighter {
    pub syntax_set: SyntaxSet,
    pub theme: Theme,
}

impl Default for SyntaxHighlighter {
    fn default() -> Self {
        let syntax_set = SyntaxSet::load_defaults_newlines();
        Self {
            syntax_set,
            theme: dark_theme(),
        }
    }
}

impl SyntaxHighlighter {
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

    pub fn highlight_lines_to_jobs(
        &self,
        path_or_name: &str,
        lines: &[String],
    ) -> Vec<egui::text::LayoutJob> {
        let syntax = self.find_syntax(path_or_name);
        let mut h = HighlightLines::new(syntax, &self.theme);

        lines
            .iter()
            .map(|line| {
                let mut job = egui::text::LayoutJob::default();
                // syntect expects trailing newline when using load_defaults_newlines
                let with_nl = format!("{}\n", line);
                match h.highlight_line(&with_nl, &self.syntax_set) {
                    Ok(ranges) => {
                        for (style, slice) in ranges {
                            let clean = slice.trim_end_matches(&['\r', '\n'][..]);
                            if !clean.is_empty() {
                                job.append(clean, 0.0, theme::code_format(syntect_color(style)));
                            }
                        }
                    }
                    Err(_) => {
                        job.append(
                            line,
                            0.0,
                            theme::code_format(theme::TEXT),
                        );
                    }
                }
                job
            })
            .collect()
    }

    /// Highlights a full text buffer for an editable `TextEdit` layouter.
    pub fn highlight_text_for_editor(
        &self,
        path_or_name: &str,
        text: &str,
    ) -> egui::text::LayoutJob {
        let syntax = self.find_syntax(path_or_name);
        let mut h = HighlightLines::new(syntax, &self.theme);
        let mut job = egui::text::LayoutJob::default();

        // Cap full-buffer highlighting to 350 KB for instant typing responsiveness.
        if text.len() > 350_000 {
            job.append(
                text,
                0.0,
                theme::code_format(theme::TEXT),
            );
            return job;
        }

        for line in syntect::util::LinesWithEndings::from(text) {
            match h.highlight_line(line, &self.syntax_set) {
                Ok(ranges) => {
                    for (style, slice) in ranges {
                        job.append(slice, 0.0, theme::code_format(syntect_color(style)));
                    }
                }
                Err(_) => {
                    job.append(
                        line,
                        0.0,
                        theme::code_format(theme::TEXT),
                    );
                }
            }
        }
        job
    }
}

fn syntect_color(style: Style) -> Color32 {
    let fg = style.foreground;
    Color32::from_rgba_unmultiplied(fg.r, fg.g, fg.b, fg.a)
}
