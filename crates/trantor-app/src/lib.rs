//! Application layer: the typed command API used by both `trantor-desktop`
//! and `trantor-cli`, plus capability reporting and data-directory policy.
//!
//! Phase 0 ships [`MockApp`], an in-memory implementation over synthetic data,
//! so the GUI and CLI can be built against the real command surface before
//! storage, scanning and search exist.

pub mod mock;
pub mod paths;

pub use mock::MockApp;

use trantor_domain::ports::CrateStatus;
use trantor_domain::{RootId, ScanRoot, SearchPage, SearchRequest, TrantorResult};

/// Aggregated index coverage shown on the health panel (`SPEC.md` UC-10).
/// Never reports "complete" while unreadable or unknown files remain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexHealth {
    pub roots: u32,
    pub files_known: u64,
    pub queued: u64,
    pub indexed: u64,
    pub skipped: u64,
    pub failed: u64,
    pub stale: u64,
    pub inaccessible: u64,
}

impl IndexHealth {
    /// True only when nothing is queued, failed, stale or inaccessible.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.queued == 0 && self.failed == 0 && self.stale == 0 && self.inaccessible == 0
    }
}

/// Commands the UI and CLI may issue. Implementations must never block the
/// caller on scanning, parsing or embedding; long work is queued.
pub trait AppCommands: Send + Sync {
    fn search(&self, request: &SearchRequest) -> TrantorResult<SearchPage>;
    fn roots(&self) -> TrantorResult<Vec<ScanRoot>>;
    fn index_health(&self) -> TrantorResult<IndexHealth>;
    fn pause_indexing(&self) -> TrantorResult<()>;
    fn resume_indexing(&self) -> TrantorResult<()>;
    fn is_paused(&self) -> bool;
    fn request_rescan(&self, root: RootId) -> TrantorResult<()>;
}

/// Status of every feature crate compiled into this build. Crates disabled by
/// Cargo features are absent from the list.
#[must_use]
pub fn capabilities() -> Vec<CrateStatus> {
    #[cfg_attr(
        not(any(
            feature = "semantic",
            feature = "integrity",
            feature = "vision",
            feature = "llm"
        )),
        allow(unused_mut)
    )]
    let mut caps = vec![
        trantor_storage::STATUS,
        trantor_fs::STATUS,
        trantor_extract::STATUS,
        trantor_search::STATUS,
    ];
    #[cfg(feature = "semantic")]
    caps.push(trantor_embed::STATUS);
    #[cfg(feature = "integrity")]
    caps.push(trantor_integrity::STATUS);
    #[cfg(feature = "vision")]
    caps.push(trantor_vision::STATUS);
    #[cfg(feature = "llm")]
    caps.push(trantor_llm::STATUS);
    caps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_capabilities_always_present() {
        let names: Vec<_> = capabilities().iter().map(|c| c.name).collect();
        for core in [
            "trantor-storage",
            "trantor-fs",
            "trantor-extract",
            "trantor-search",
        ] {
            assert!(names.contains(&core), "{core} missing");
        }
    }

    #[test]
    fn health_with_failures_is_not_complete() {
        let h = IndexHealth {
            failed: 1,
            ..IndexHealth::default()
        };
        assert!(!h.is_complete());
        assert!(IndexHealth::default().is_complete());
    }
}
