//! Trantor desktop library: the GUI-independent view model.
//!
//! Kept separate from the `trantor` binary so it can be unit tested headless
//! and reused by UI smoke tests.

pub mod state;
pub mod update;
