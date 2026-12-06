//! Filesystem enumeration and exclusion rules for Trantor (workstream B).
//!
//! Phase 1 delivers the **scanner**: a deterministic, resumable walk of an
//! approved root that enforces ADR-0007 and hands batches of
//! [`DiscoveredFile`](trantor_domain::DiscoveredFile)s to a
//! [`DiscoverySink`](trantor_domain::ports::DiscoverySink). It never touches
//! SQLite or UI state; persistence goes through the domain ports.
//!
//! - [`Scanner`] implements [`FileEnumerator`](trantor_domain::ports::FileEnumerator)
//!   (full walk), [`Scanner::walk_session`] (resume from a checkpoint) and
//!   [`Scanner::scan_root`] (begin, walk, complete, offline handling).
//! - [`policy`]: hard deny list, exclusion globs, sensitive names and the
//!   content profile (documents, PDFs and images get content work; every
//!   other file is recorded by name and metadata only).
//! - [`inspect_root`]: root kind (network detection) and volume identity
//!   for add-root.
//!
//! Change watching (`ChangeSource`) is not implemented yet; ADR-0003 is
//! being revised around a background process and the NTFS change journal.
//! A watcher can reuse [`Scanner`] and [`policy::PathPolicy`] for targeted
//! re-walks.

mod driver;
pub mod platform;
pub mod policy;
mod walker;

pub use driver::{ScanOutcome, ScanReport};
pub use platform::inspect_root;
pub use policy::{ContentProfile, PathPolicy};
pub use walker::{
    ScanOptions, Scanner, WalkEnd, decode_checkpoint, encode_checkpoint, reasons, walk_order,
};

use trantor_domain::ports::CrateStatus;

/// Implementation status reported by `trantor doctor`.
pub const STATUS: CrateStatus = CrateStatus {
    name: env!("CARGO_PKG_NAME"),
    phase: 1,
    implemented: true,
};

#[cfg(test)]
mod tests {
    #[test]
    fn reports_implemented_status() {
        let s = super::STATUS;
        assert_eq!((s.name, s.implemented), ("trantor-fs", true));
    }
}
