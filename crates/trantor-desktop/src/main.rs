//! Trantor desktop entry point: an Explorer-style window over the local
//! index (Phase 1: folders, file-type dashboard, filename search).

// Hide the console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(feature = "gui")]
mod actions;
#[cfg(feature = "gui")]
mod document;
#[cfg(feature = "gui")]
mod ui;

#[cfg(feature = "gui")]
fn main() -> std::process::ExitCode {
    // Read the local UTC offset before any other thread starts.
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    // Remove the exe an update left behind (`trantor.exe.old`).
    if let Ok(exe) = std::env::current_exe() {
        trantor_desktop::update::clean_after_update(&exe);
    }
    let app = trantor_app::LocalApp::open_default().map_err(|e| e.to_string());
    match ui::run(app, offset) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("trantor: failed to start the window: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(feature = "gui"))]
fn main() {
    // Keep the view model referenced so headless builds type-check it.
    let _ = trantor_desktop::state::DesktopState::new(trantor_app::MockApp::with_sample_data());
    eprintln!(
        "trantor {}: built without the `gui` feature",
        env!("CARGO_PKG_VERSION")
    );
}
