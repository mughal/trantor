//! Content extraction (text, Markdown, CSV, PDF, Office) with provenance for Trantor.
//!
//! **Phase 0 stub.** Owned by workstream D (Extraction); real implementation lands in
//! Phase 2 (see `ROADMAP.md`). Will implement `ContentExtractor`. Never executes embedded scripts or macros.
//!
//! Until then the crate exposes only [`STATUS`] so the app and `doctor`
//! can report the capability honestly instead of pretending it exists.

use trantor_domain::ports::CrateStatus;

/// Implementation status reported by `trantor doctor`.
pub const STATUS: CrateStatus = CrateStatus {
    name: env!("CARGO_PKG_NAME"),
    phase: 2,
    implemented: false,
};

#[cfg(test)]
mod tests {
    #[test]
    fn reports_stub_status() {
        let s = super::STATUS;
        assert_eq!((s.name, s.implemented), ("trantor-extract", false));
    }
}
