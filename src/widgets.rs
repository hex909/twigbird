//! Small building blocks shared by the panels.

use eframe::egui::{
    self, pos2, text::LayoutJob, vec2, Align, Align2, Color32, Id, Layout, Margin, Painter, Pos2,
    Rect, Response, Rounding, Sense, TextEdit, Ui, UiBuilder, WidgetInfo, WidgetType,
};
use egui_phosphor::regular as icon;

use crate::theme;

/// Left and right padding inside the sidebar.
pub const PAD: f32 = 12.0;
const BUTTON: f32 = 22.0;

pub fn paint_icon(painter: &Painter, center: Pos2, glyph: &str, size: f32, color: Color32) {
    painter.text(
        center,
        Align2::CENTER_CENTER,
        glyph,
        theme::icon_font(size),
        color,
    );
}

pub struct Text<'a> {
    pub text: &'a str,
    pub size: f32,
    pub color: Color32,
    pub strike: bool,
}

impl<'a> Text<'a> {
    pub fn new(text: &'a str, size: f32, color: Color32) -> Self {
        Self {
            text,
            size,
            color,
            strike: false,
        }
    }
}

/// Paints one line of text, cut with "…" at `max_x`. Returns where it ended.
pub fn paint_text(painter: &Painter, left_center: Pos2, max_x: f32, text: Text<'_>) -> f32 {
    let mut format = theme::ui_format(text.size, text.color);
    if text.strike {
        format.strikethrough = theme::stroke(1.0, text.color);
    }
    paint_job(
        painter,
        left_center,
        max_x,
        LayoutJob::single_section(text.text.to_owned(), format),
    )
}

pub fn paint_job(painter: &Painter, left_center: Pos2, max_x: f32, mut job: LayoutJob) -> f32 {
    let width = max_x - left_center.x;
    if width < 8.0 {
        return left_center.x;
    }
    job.wrap.max_width = width;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = painter.layout_job(job);
    let pos = pos2(left_center.x, left_center.y - galley.size().y / 2.0);
    let end = pos.x + galley.size().x;
    painter.galley(pos, galley, theme::TEXT);
    end
}

fn focus_ring(ui: &Ui, resp: &Response, rounding: f32) {
    if resp.has_focus() {
        ui.painter().rect_stroke(
            resp.rect.shrink(0.5),
            Rounding::same(rounding),
            theme::stroke(1.0, theme::ACCENT),
        );
    }
}

/// Icon button at a fixed place. `id` must be unique in the window.
pub fn icon_button_at(ui: &Ui, center: Pos2, id: Id, glyph: &str, label: &str) -> Response {
    let rect = Rect::from_center_size(center, vec2(BUTTON, BUTTON));
    let resp = ui.interact(rect, id, Sense::click());
    paint_icon_button(ui, &resp, glyph, label, false)
}

pub fn icon_button(ui: &mut Ui, glyph: &str, label: &str) -> Response {
    icon_toggle(ui, glyph, label, false)
}

pub fn icon_toggle(ui: &mut Ui, glyph: &str, label: &str, on: bool) -> Response {
    let (_, resp) = ui.allocate_exact_size(vec2(BUTTON, BUTTON), Sense::click());
    paint_icon_button(ui, &resp, glyph, label, on)
}

fn paint_icon_button(ui: &Ui, resp: &Response, glyph: &str, label: &str, on: bool) -> Response {
    let enabled = ui.is_enabled();
    resp.widget_info(|| WidgetInfo::labeled(WidgetType::Button, enabled, label));
    let fill = if on {
        theme::BG_SELECTED
    } else if resp.is_pointer_button_down_on() {
        Color32::from_white_alpha(32)
    } else if resp.hovered() {
        Color32::from_white_alpha(18)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(resp.rect, 5.0, fill);
    let color = if resp.hovered() || on {
        theme::TEXT_STRONG
    } else {
        theme::TEXT
    };
    paint_icon(ui.painter(), resp.rect.center(), glyph, 15.0, color);
    focus_ring(ui, resp, 5.0);
    resp.clone().on_hover_text(label)
}

/// A full-width clickable list row with hover and selection colors. Painting
/// happens inside a fixed rectangle, so content can never widen the panel.
pub fn list_row(ui: &mut Ui, height: f32, selected: bool, label: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, label));
    let fill = if selected {
        theme::BG_SELECTED
    } else if ui.rect_contains_pointer(rect) {
        theme::BG_HOVER
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 0.0, fill);
    focus_ring(ui, &resp, 0.0);
    resp
}

/// Whether a row should show its buttons: while the pointer is over it, or while
/// the keyboard focus is on the row or on one of those buttons.
pub fn shows_buttons(ui: &Ui, row: &Response, buttons: &[Id]) -> bool {
    let focused = ui.memory(|m| m.focused());
    ui.rect_contains_pointer(row.rect)
        || focused.is_some_and(|id| id == row.id || buttons.contains(&id))
}

/// Small number in a pill, right-aligned at `right`. Returns its left edge.
pub fn count_badge(painter: &Painter, right: f32, center_y: f32, count: usize) -> f32 {
    let galley = painter.layout_no_wrap(count.to_string(), theme::ui_font(11.0), theme::TEXT);
    let size = vec2((galley.size().x + 10.0).max(18.0), 17.0);
    let rect = Rect::from_min_size(pos2(right - size.x, center_y - size.y / 2.0), size);
    painter.rect_filled(rect, 8.5, theme::BG_BADGE);
    painter.galley(rect.center() - galley.size() / 2.0, galley, theme::TEXT);
    rect.left()
}

/// Panel title with icon buttons on the right.
pub fn panel_header(ui: &mut Ui, title: &str, buttons: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::hover());
    paint_text(
        ui.painter(),
        pos2(rect.left() + PAD, rect.center().y),
        rect.right() - 80.0,
        Text::new(title, 11.5, theme::TEXT_MUTED),
    );
    let mut right = ui.new_child(
        UiBuilder::new()
            .max_rect(rect.shrink2(vec2(8.0, 0.0)))
            .layout(Layout::right_to_left(Align::Center)),
    );
    right.spacing_mut().item_spacing.x = 2.0;
    buttons(&mut right);
}

/// Collapsible section title. The caller paints the right side of the row.
pub fn section_header(ui: &mut Ui, title: &str, open: bool) -> Response {
    let resp = list_row(ui, theme::LIST_ROW, false, title);
    let y = resp.rect.center().y;
    let caret = if open {
        icon::CARET_DOWN
    } else {
        icon::CARET_RIGHT
    };
    paint_icon(
        ui.painter(),
        pos2(resp.rect.left() + 12.0, y),
        caret,
        11.0,
        theme::TEXT,
    );
    paint_text(
        ui.painter(),
        pos2(resp.rect.left() + 22.0, y),
        resp.rect.right() - 80.0,
        Text::new(title, 12.0, theme::TEXT_STRONG),
    );
    resp
}

/// Single-line text field that spans the sidebar. `trailing` keeps room on the
/// right for buttons; the full rectangle is returned so they can be placed.
pub fn text_input(
    ui: &mut Ui,
    id: Id,
    text: &mut String,
    hint: &str,
    trailing: f32,
) -> (Response, Rect) {
    let (row, _) = ui.allocate_exact_size(vec2(ui.available_width(), 28.0), Sense::hover());
    let rect = row.shrink2(vec2(PAD, 0.0));
    paint_input_frame(ui, rect, id);
    let inner = Rect::from_min_max(
        pos2(rect.left() + 8.0, rect.top()),
        pos2(rect.right() - 8.0 - trailing, rect.bottom()),
    );
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let resp = child.add(
        TextEdit::singleline(text)
            .id(id)
            .frame(false)
            .margin(Margin::ZERO)
            .hint_text(egui::RichText::new(hint).color(theme::TEXT_DISABLED))
            .desired_width(inner.width()),
    );
    (resp, rect)
}

pub fn paint_input_frame(ui: &Ui, rect: Rect, id: Id) {
    let focused = ui.memory(|m| m.has_focus(id));
    let border = if focused {
        theme::ACCENT
    } else {
        theme::BORDER_INPUT
    };
    ui.painter()
        .rect(rect, 4.0, theme::BG_INPUT, theme::stroke(1.0, border));
}

pub fn plain_button(ui: &mut Ui, text: &str) -> Response {
    ui.button(egui::RichText::new(text).color(theme::TEXT_STRONG))
}

pub fn filled_button(ui: &mut Ui, text: &str, fill: Color32, hover: Color32) -> Response {
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        w.inactive.weak_bg_fill = fill;
        w.hovered.weak_bg_fill = hover;
        w.active.weak_bg_fill = hover;
        ui.add(egui::Button::new(
            egui::RichText::new(text).color(Color32::WHITE),
        ))
    })
    .inner
}

/// Icon and color for a file name.
pub fn file_icon(name: &str) -> (&'static str, Color32) {
    const ORANGE: Color32 = Color32::from_rgb(222, 140, 100);
    const YELLOW: Color32 = Color32::from_rgb(214, 190, 100);
    const BLUE: Color32 = Color32::from_rgb(90, 160, 205);
    const GREEN: Color32 = Color32::from_rgb(140, 185, 110);
    const PURPLE: Color32 = Color32::from_rgb(170, 130, 200);
    const GREY: Color32 = Color32::from_rgb(140, 145, 150);

    let lower = name.to_lowercase();
    let ext = lower.rsplit_once('.').map_or("", |(_, e)| e);
    match ext {
        "rs" => (icon::FILE_RS, ORANGE),
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" => (icon::GEAR_SIX, GREY),
        "lock" => (icon::LOCK, GREY),
        "md" | "markdown" => (icon::MARKDOWN_LOGO, BLUE),
        "json" | "jsonc" => (icon::BRACKETS_CURLY, YELLOW),
        "js" | "mjs" | "cjs" => (icon::FILE_JS, YELLOW),
        "jsx" => (icon::FILE_JSX, BLUE),
        "ts" => (icon::FILE_TS, BLUE),
        "tsx" => (icon::FILE_TSX, BLUE),
        "html" | "htm" => (icon::FILE_HTML, ORANGE),
        "css" | "scss" | "less" => (icon::FILE_CSS, BLUE),
        "py" => (icon::FILE_PY, YELLOW),
        "c" | "h" => (icon::FILE_C, BLUE),
        "cpp" | "cc" | "hpp" => (icon::FILE_CPP, BLUE),
        "vue" => (icon::FILE_VUE, GREEN),
        "sh" | "bash" | "zsh" | "fish" => (icon::TERMINAL_WINDOW, GREEN),
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "ico" | "bmp" => (icon::FILE_IMAGE, PURPLE),
        "svg" => (icon::FILE_SVG, PURPLE),
        "zip" | "gz" | "tar" | "7z" => (icon::FILE_ZIP, GREY),
        "go" | "java" | "kt" | "swift" | "rb" | "php" | "lua" | "sql" | "cs" => {
            (icon::FILE_CODE, BLUE)
        }
        _ if lower.starts_with(".git") => (icon::GIT_BRANCH, ORANGE),
        "txt" => (icon::FILE_TEXT, GREY),
        _ => (icon::FILE, GREY),
    }
}

/// Splits `src/app/main.rs` into `main.rs` and `src/app`.
pub fn split_path(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((dir, name)) => (name, dir),
        None => (path, ""),
    }
}
