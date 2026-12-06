//! Local embedding models and model registry for Trantor (ONNX, optional).
//!
//! **Phase 0 stub.** Owned by workstream E (Search & embeddings); real implementation lands in
//! Phase 3 (see `ROADMAP.md`). Will implement `Embedder`. Models are local and never downloaded automatically.
//!
//! Until then the crate exposes only [`STATUS`] so the app and `doctor`
//! can report the capability honestly instead of pretending it exists.

use trantor_domain::ports::CrateStatus;

/// Implementation status reported by `trantor doctor`.
pub const STATUS: CrateStatus = CrateStatus {
    name: env!("CARGO_PKG_NAME"),
    phase: 3,
    implemented: false,
};

#[cfg(test)]
mod tests {
    #[test]
    fn reports_stub_status() {
        let s = super::STATUS;
        assert_eq!((s.name, s.implemented), ("trantor-embed", false));
    }
}
