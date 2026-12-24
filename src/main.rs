// Windows opens a black console window next to the app without this. Debug
// builds keep it, to show messages.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::path::PathBuf;

use eframe::egui;
use twigbird::app::{start_folder, system_start_folders, TwigbirdApp};
use twigbird::brand;

fn main() -> eframe::Result<()> {
    let given = env::args_os().nth(1);
    if given.as_deref() == Some("--version".as_ref()) {
        println!("{} {}", brand::NAME, env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let folder = start_folder(
        given.map(PathBuf::from),
        env::current_dir().ok(),
        &system_start_folders(),
    );

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1320.0, 820.0])
            .with_min_inner_size([860.0, 560.0])
            .with_title(brand::NAME)
            .with_icon(brand::window_icon())
            // macOS: draw our own title bar and keep the native window buttons.
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false),
        ..Default::default()
    };

    eframe::run_native(
        brand::NAME,
        options,
        Box::new(|cc| Ok(Box::new(TwigbirdApp::new(cc, folder)))),
    )
}
