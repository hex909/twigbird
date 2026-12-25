//! The app's name and icon.

use eframe::egui;

pub const NAME: &str = "Twigbird";

const ICON: &[u8] = include_bytes!("../assets/icon.png");
/// Mac icons keep an empty margin around the shape, like the others in the Dock.
pub(crate) const ICON_MAC: &[u8] = include_bytes!("../assets/icon-mac.png");

/// Icon for the window, the taskbar and the Dock.
pub fn window_icon() -> egui::IconData {
    decode(if cfg!(target_os = "macos") {
        ICON_MAC
    } else {
        ICON
    })
}

/// The icon as an image that can be drawn inside the window.
pub fn load_logo(ctx: &egui::Context) -> egui::TextureHandle {
    let icon = decode(ICON);
    let size = [icon.width as usize, icon.height as usize];
    let image = egui::ColorImage::from_rgba_unmultiplied(size, &icon.rgba);
    ctx.load_texture("logo", image, egui::TextureOptions::LINEAR)
}

fn decode(png: &[u8]) -> egui::IconData {
    eframe::icon_data::from_png_bytes(png).expect("the built-in icon is a valid PNG")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_load_and_have_clear_corners() {
        for png in [ICON, ICON_MAC] {
            let icon = decode(png);
            assert_eq!(icon.width, icon.height);
            assert!(icon.width >= 256);
            assert_eq!(icon.rgba[3], 0, "the corner must be see-through");
        }
    }
}
