use std::env;
use std::path::PathBuf;

use eframe::egui;
use gitscope::app::{start_folder, GitScopeApp};

fn main() -> eframe::Result<()> {
    let folder = start_folder(
        env::args_os().nth(1).map(PathBuf::from),
        env::current_dir().ok(),
    );

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1320.0, 820.0])
            .with_min_inner_size([860.0, 560.0])
            .with_title("GitScope")
            // macOS: draw our own title bar and keep the native window buttons.
            .with_fullsize_content_view(true)
            .with_titlebar_shown(false)
            .with_title_shown(false),
        ..Default::default()
    };

    eframe::run_native(
        "GitScope",
        options,
        Box::new(|cc| Ok(Box::new(GitScopeApp::new(cc, folder)))),
    )
}
