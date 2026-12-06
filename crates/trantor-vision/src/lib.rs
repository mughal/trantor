//! Image hashing, perceptual hashes, visual embeddings and crop verification for Trantor.
//!
//! **Phase 0 stub.** Owned by workstream G (Visual search); real implementation lands in
//! Phase 5 (see `ROADMAP.md`). Match types (identical, near-identical, similar, contained) stay distinct.
//!
//! Until then the crate exposes only [`STATUS`] so the app and `doctor`
//! can report the capability honestly instead of pretending it exists.

use trantor_domain::ports::CrateStatus;

/// Implementation status reported by `trantor doctor`.
pub const STATUS: CrateStatus = CrateStatus {
    name: env!("CARGO_PKG_NAME"),
    phase: 5,
    implemented: false,
};

#[cfg(test)]
mod tests {
    #[test]
    fn reports_stub_status() {
        let s = super::STATUS;
        assert_eq!((s.name, s.implemented), ("trantor-vision", false));
    }
}
