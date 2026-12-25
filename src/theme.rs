//! Colors, fonts and sizes used across the whole window.

use std::sync::Arc;

use eframe::egui::{
    self, epaint::Shadow, style::ScrollStyle, Color32, FontData, FontDefinitions, FontFamily,
    FontId, FontTweak, Margin, Rounding, Stroke, TextFormat, TextStyle, Vec2,
};

use crate::git::GitFileStatus;

/// Title bar, activity bar, sidebar, inactive tabs and status bar.
pub const BG_SHELL: Color32 = Color32::from_rgb(24, 24, 24);
pub const BG_EDITOR: Color32 = Color32::from_rgb(31, 31, 31);
pub const BG_INPUT: Color32 = Color32::from_rgb(43, 43, 43);
pub const BG_POPUP: Color32 = Color32::from_rgb(37, 37, 38);
pub const BG_HOVER: Color32 = Color32::from_rgb(42, 45, 46);
pub const BG_SELECTED: Color32 = Color32::from_rgb(4, 57, 94);
pub const BG_BADGE: Color32 = Color32::from_rgb(58, 58, 60);
pub const BORDER: Color32 = Color32::from_rgb(43, 43, 43);
pub const BORDER_INPUT: Color32 = Color32::from_rgb(60, 60, 60);

pub const ACCENT: Color32 = Color32::from_rgb(0, 120, 212);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(2, 110, 193);
pub const DANGER: Color32 = Color32::from_rgb(190, 60, 55);
pub const DANGER_HOVER: Color32 = Color32::from_rgb(170, 50, 46);

pub const TEXT_STRONG: Color32 = Color32::from_rgb(240, 240, 240);
pub const TEXT: Color32 = Color32::from_rgb(204, 204, 204);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(150, 150, 150);
pub const TEXT_DISABLED: Color32 = Color32::from_rgb(105, 105, 105);
pub const LINE_NUMBER: Color32 = Color32::from_rgb(110, 118, 129);
pub const LINE_MARK: Color32 = Color32::from_rgb(58, 54, 32);
pub const MATCH_MARK: Color32 = Color32::from_rgb(98, 57, 21);
pub const INDENT_GUIDE: Color32 = Color32::from_rgb(52, 52, 52);

pub const GIT_MODIFIED: Color32 = Color32::from_rgb(226, 192, 141);
pub const GIT_ADDED: Color32 = Color32::from_rgb(115, 201, 145);
pub const GIT_DELETED: Color32 = Color32::from_rgb(241, 120, 110);
pub const GIT_CONFLICT: Color32 = Color32::from_rgb(228, 103, 160);

pub const DIFF_ADD: Color32 = Color32::from_rgb(35, 50, 38);
pub const DIFF_ADD_WORD: Color32 = Color32::from_rgb(47, 92, 58);
pub const DIFF_REM: Color32 = Color32::from_rgb(58, 34, 35);
pub const DIFF_REM_WORD: Color32 = Color32::from_rgb(116, 48, 48);
pub const DIFF_EMPTY: Color32 = Color32::from_rgb(26, 26, 26);

pub const CODE_SIZE: f32 = 13.0;
/// Height of one line of code, everywhere code is shown.
pub const CODE_ROW: f32 = 20.0;
/// Height of one row in the sidebar lists.
pub const LIST_ROW: f32 = 24.0;

const ICONS: &str = "icons";

pub fn stroke(width: f32, color: Color32) -> Stroke {
    Stroke::new(width, color)
}

pub fn code_font() -> FontId {
    FontId::monospace(CODE_SIZE)
}

pub fn ui_font(size: f32) -> FontId {
    FontId::proportional(size)
}

/// One line of code: every line is `CODE_ROW` high, whatever it contains.
pub fn code_format(color: Color32) -> TextFormat {
    TextFormat {
        font_id: code_font(),
        line_height: Some(CODE_ROW),
        color,
        ..Default::default()
    }
}

/// Interface text. The system font is drawn a touch tight at small sizes.
pub fn ui_format(size: f32, color: Color32) -> TextFormat {
    TextFormat {
        font_id: ui_font(size),
        extra_letter_spacing: 0.2,
        color,
        ..Default::default()
    }
}

pub fn icon_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(ICONS.into()))
}

pub fn status_color(status: GitFileStatus) -> Color32 {
    match status {
        GitFileStatus::Modified | GitFileStatus::Renamed | GitFileStatus::Copied => GIT_MODIFIED,
        GitFileStatus::Added | GitFileStatus::Untracked => GIT_ADDED,
        GitFileStatus::Deleted => GIT_DELETED,
        GitFileStatus::Conflicted => GIT_CONFLICT,
    }
}

pub fn apply(ctx: &egui::Context) {
    ctx.set_fonts(fonts());
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        style.text_styles = [
            (TextStyle::Small, ui_font(11.0)),
            (TextStyle::Body, ui_font(13.0)),
            (TextStyle::Button, ui_font(13.0)),
            (TextStyle::Heading, ui_font(18.0)),
            (TextStyle::Monospace, code_font()),
        ]
        .into();

        style.spacing.button_padding = Vec2::new(12.0, 5.0);
        style.spacing.scroll = ScrollStyle {
            bar_width: 10.0,
            floating_width: 4.0,
            foreground_color: true,
            dormant_handle_opacity: 0.0,
            active_handle_opacity: 0.25,
            interact_handle_opacity: 0.45,
            ..ScrollStyle::floating()
        };
        style.interaction.tooltip_delay = 0.4;

        let v = &mut style.visuals;
        *v = egui::Visuals::dark();
        v.panel_fill = BG_EDITOR;
        v.window_fill = BG_POPUP;
        v.window_stroke = stroke(1.0, BORDER_INPUT);
        v.window_rounding = Rounding::same(8.0);
        v.menu_rounding = Rounding::same(6.0);
        v.extreme_bg_color = BG_INPUT;
        v.clip_rect_margin = 0.0;
        v.selection.bg_fill = Color32::from_rgb(38, 79, 120);
        v.selection.stroke = stroke(1.0, TEXT_STRONG);
        v.popup_shadow = Shadow {
            offset: Vec2::new(0.0, 6.0),
            blur: 18.0,
            spread: 0.0,
            color: Color32::from_black_alpha(120),
        };
        v.window_shadow = v.popup_shadow;

        v.widgets.noninteractive.bg_stroke = stroke(1.0, BORDER);
        v.widgets.noninteractive.fg_stroke = stroke(1.0, TEXT);
        v.widgets.inactive.fg_stroke = stroke(1.0, TEXT);
        // Also the color of the sidebar edge while it is hovered or dragged.
        v.widgets.hovered.fg_stroke = stroke(1.0, TEXT_MUTED);
        v.widgets.active.fg_stroke = stroke(1.0, TEXT_MUTED);
        v.widgets.hovered.bg_stroke = Stroke::NONE;
        v.widgets.active.bg_stroke = Stroke::NONE;
        v.widgets.inactive.weak_bg_fill = BG_BADGE;
        v.widgets.hovered.weak_bg_fill = Color32::from_rgb(70, 70, 72);
        v.widgets.active.weak_bg_fill = Color32::from_rgb(80, 80, 82);
        for w in [
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
        ] {
            w.rounding = Rounding::same(4.0);
            w.expansion = 0.0;
        }
        style.spacing.menu_margin = Margin::same(4.0);
    });
}

/// The operating system's own fonts when we can find them, so the window looks
/// native. egui's built-in fonts stay behind them as a fallback.
fn fonts() -> FontDefinitions {
    let mut fonts = FontDefinitions::default();

    fonts.font_data.insert(
        ICONS.to_owned(),
        Arc::new(egui_phosphor::Variant::Regular.font_data()),
    );
    fonts
        .families
        .insert(FontFamily::Name(ICONS.into()), vec![ICONS.to_owned()]);

    let ui = [
        "/System/Library/Fonts/SFNS.ttf",
        "C:\\Windows\\Fonts\\segoeui.ttf",
    ];
    let code = [
        "/System/Library/Fonts/SFNSMono.ttf",
        "C:\\Windows\\Fonts\\CascadiaMono.ttf",
        "C:\\Windows\\Fonts\\consola.ttf",
    ];
    // egui puts text at the top of a tall line; this centers code in `CODE_ROW`.
    let centered = FontTweak {
        y_offset: 2.0,
        ..Default::default()
    };
    for (name, family, paths, tweak) in [
        (
            "system-ui",
            FontFamily::Proportional,
            &ui[..],
            FontTweak::default(),
        ),
        ("system-code", FontFamily::Monospace, &code[..], centered),
    ] {
        if let Some(bytes) = paths.iter().find_map(|p| map_file(p)) {
            fonts.font_data.insert(
                name.to_owned(),
                Arc::new(FontData::from_static(bytes).tweak(tweak)),
            );
            fonts
                .families
                .entry(family)
                .or_default()
                .insert(0, name.to_owned());
        }
    }
    fonts
}

/// The bytes of a font, which stays in use until the app ends.
#[cfg(target_os = "macos")]
fn map_file(path: &str) -> Option<&'static [u8]> {
    use std::os::fd::AsRawFd;

    let file = std::fs::File::open(path).ok()?;
    let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
    if len == 0 {
        return None;
    }
    // Leaves the font in the file, where it takes no memory of ours.
    // SAFETY: fonts of the system don't change, and this is never unmapped.
    unsafe {
        let (read, private) = (libc::PROT_READ, libc::MAP_PRIVATE);
        let start = libc::mmap(std::ptr::null_mut(), len, read, private, file.as_raw_fd(), 0);
        (start != libc::MAP_FAILED).then(|| std::slice::from_raw_parts(start.cast(), len))
    }
}

/// The bytes of a font, which stays in use until the app ends.
#[cfg(not(target_os = "macos"))]
fn map_file(path: &str) -> Option<&'static [u8]> {
    std::fs::read(path).ok().map(|bytes| &*bytes.leak())
}
