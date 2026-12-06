//! Event envelope and domain events (`SPEC.md` §2.2, §6.2, §10).
//!
//! The envelope is versioned so persisted events and any future local IPC can
//! evolve safely.

use crate::{EventId, FileId, JobId, RootId, Timestamp};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Where a change was learned from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventSource {
    Scan,
    Watcher,
    UsnJournal,
    Reconcile,
    Integrity,
    User,
}

/// How strongly a change has been confirmed. Observed watcher events are not
/// the same as verified changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationLevel {
    /// Notification only; not yet confirmed.
    Observed,
    /// Confirmed by stat (size/mtime).
    MetadataConfirmed,
    /// Confirmed by content hash.
    HashConfirmed,
    /// Detected during reconciliation after a gap; exact timing unknown.
    GapReconciled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Created,
    Modified,
    Deleted,
    Renamed,
    Offline,
    Unverifiable,
}

/// Domain events emitted by workers and consumed by the app/UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum DomainEvent {
    FileChanged {
        file_id: Option<FileId>,
        root_id: RootId,
        path: PathBuf,
        previous_path: Option<PathBuf>,
        change: ChangeKind,
        verification: VerificationLevel,
    },
    RootStateChanged {
        root_id: RootId,
        state: crate::RootState,
    },
    ScanProgress {
        root_id: RootId,
        discovered: u64,
        failed: u64,
    },
    JobFinished {
        job_id: JobId,
        status: crate::JobStatus,
    },
    /// Watcher overflow or missed events; a reconcile must be scheduled and
    /// shown to the user.
    ReconcileRequired { root_id: RootId, reason: String },
}

/// Versioned wrapper for every event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub id: EventId,
    /// [`crate::CONTRACT_VERSION`] at the time of emission.
    pub schema_version: u32,
    #[serde(with = "time::serde::rfc3339")]
    pub occurred_at: Timestamp,
    pub source: EventSource,
    pub event: DomainEvent,
}

impl EventEnvelope {
    /// Wrap an event, stamping it with a new ID, the current time and the
    /// current contract version.
    #[must_use]
    pub fn now(source: EventSource, event: DomainEvent) -> Self {
        Self {
            id: EventId::new(),
            schema_version: crate::CONTRACT_VERSION,
            occurred_at: time::OffsetDateTime::now_utc(),
            source,
            event,
        }
    }
}
