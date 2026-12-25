pub mod app;
pub mod brand;
pub mod code_area;
pub mod code_view;
pub mod diff;
pub mod editor;
pub mod explorer;
pub mod git;
pub mod highlight;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub mod mac;
pub mod quit_guard;
pub mod search;
pub mod tabs;
pub mod text;
pub mod theme;
pub mod widgets;
