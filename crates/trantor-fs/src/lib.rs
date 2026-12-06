//! Filesystem enumeration, exclusion rules, directory watching and reconciliation for Trantor.
//!
//! **Phase 0 stub.** Owned by workstream B (Filesystem); real implementation lands in
//! Phase 1 (see `ROADMAP.md`). Will implement `FileEnumerator` and `ChangeSource` from `trantor_domain::ports`. Must not touch SQLite or UI state directly.
//!
//! Until then the crate exposes only [`STATUS`] so the app and `doctor`
//! can report the capability honestly instead of pretending it exists.

use trantor_domain::ports::CrateStatus;

/// Implementation status reported by `trantor doctor`.
pub const STATUS: CrateStatus = CrateStatus {
    name: env!("CARGO_PKG_NAME"),
    phase: 1,
    implemented: false,
};

#[cfg(test)]
mod tests {
    #[test]
    fn reports_stub_status() {
        let s = super::STATUS;
        assert_eq!((s.name, s.implemented), ("trantor-fs", false));
    }
}
