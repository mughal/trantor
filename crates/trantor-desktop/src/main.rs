//! Trantor desktop entry point.
//!
//! Phase 0: a native window over [`trantor_app::MockApp`] with search,
//! keyboard selection, index health and pause/resume. Results are synthetic
//! and the window says so.

// Hide the console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(feature = "gui")]
mod ui;

#[cfg(feature = "gui")]
fn main() -> std::process::ExitCode {
    match ui::run() {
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
