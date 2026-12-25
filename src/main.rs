// Windows opens a black console window next to the app without this. Debug
// builds keep it, to show messages.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::env;
use std::path::PathBuf;

use eframe::egui;
use twigbird::app::{start_folder, system_start_folders};
use twigbird::brand;

fn main() -> anyhow::Result<()> {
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

    let window = egui::ViewportBuilder::default()
        .with_inner_size([1320.0, 820.0])
        .with_min_inner_size([860.0, 560.0])
        .with_title(brand::NAME)
        .with_icon(brand::window_icon())
        // macOS: draw our own title bar and keep the native window buttons.
        .with_fullsize_content_view(true)
        .with_titlebar_shown(false)
        .with_title_shown(false);
    run(window, folder)
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
use twigbird::mac::run;

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
fn run(viewport: egui::ViewportBuilder, folder: Option<PathBuf>) -> anyhow::Result<()> {
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        brand::NAME,
        options,
        Box::new(|cc| Ok(Box::new(twigbird::app::TwigbirdApp::new(&cc.egui_ctx, folder)))),
    )
    .map_err(|err| anyhow::anyhow!("{err}"))
}
