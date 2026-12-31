#[cfg(target_os = "macos")]
mod app;
#[cfg(target_os = "macos")]
mod canvas;
#[cfg(target_os = "macos")]
mod capture;
#[cfg(target_os = "macos")]
mod ear;
#[cfg(target_os = "macos")]
mod editor;
#[cfg(target_os = "macos")]
mod host;
#[cfg(target_os = "macos")]
mod hotkeys;
#[cfg(target_os = "macos")]
mod library;
#[cfg(target_os = "macos")]
mod memory;
#[cfg(target_os = "macos")]
mod overlay;
#[cfg(target_os = "macos")]
mod recorder;
#[cfg(target_os = "macos")]
mod save_panel;
#[cfg(target_os = "macos")]
mod settings;
#[cfg(target_os = "macos")]
mod trim;
#[cfg(target_os = "macos")]
mod update;

fn main() {
    #[cfg(target_os = "macos")]
    if std::env::args().nth(1).as_deref() == Some(papershot_core::update::REPLACE) {
        let _ = papershot_core::update::replace::<update::System>();
    } else {
        app::run();
    }
}
