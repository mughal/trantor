//! Port traits implemented by feature crates and consumed by `trantor-app`.
//!
//! These are the Phase 0 contract versions of the conceptual interfaces in
//! `SPEC.md` §4.1. They are deliberately synchronous; long operations take a
//! [`CancelToken`] and report through sinks with bounded batches.

use crate::{
    CancelToken, ChunkRecord, DiscoveredFile, EventEnvelope, FileId, FileRecord, JobCounts, JobId,
    JobKind, JobRecord, JobStatus, NewRoot, RootId, RootPolicy, RootState, ScanRoot, SearchPage,
    SearchRequest, Timestamp, TrantorError, TrantorResult,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Summary returned when a scan finishes or stops.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanSummary {
    pub discovered: u64,
    pub skipped: u64,
    pub failed: u64,
    /// False if cancelled or the root went offline; missing-file marking must
    /// only happen when this is true.
    pub completed: bool,
}

/// Receives batches of discovered files for one root and scan generation.
/// Implementations persist each batch before returning so scans are
/// resumable; an error means the batch was not stored and the walk should stop.
pub trait DiscoverySink: Send + Sync {
    fn accept_batch(&self, batch: Vec<DiscoveredFile>) -> TrantorResult<()>;
}

/// Receives change events from a watcher or reconciler.
pub trait EventSink: Send + Sync {
    fn publish(&self, event: EventEnvelope) -> TrantorResult<()>;
}

/// Enumerates a root (owned by `trantor-fs`).
pub trait FileEnumerator: Send + Sync {
    fn walk(
        &self,
        root: &ScanRoot,
        sink: &dyn DiscoverySink,
        cancel: &CancelToken,
    ) -> TrantorResult<ScanSummary>;
}

/// Watches a root for changes (owned by `trantor-fs`).
pub trait ChangeSource: Send + Sync {
    fn start(&self, root: &ScanRoot, sink: std::sync::Arc<dyn EventSink>) -> TrantorResult<()>;
    fn stop(&self, root: &ScanRoot) -> TrantorResult<()>;
}

/// Output of a content extractor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedDocument {
    pub extractor: String,
    pub extractor_version: u32,
    pub chunks: Vec<ChunkRecord>,
    /// Non-fatal issues (e.g. a page that failed to decode).
    pub warnings: Vec<String>,
}

/// Extracts text from one file (owned by `trantor-extract`).
pub trait ContentExtractor: Send + Sync {
    fn name(&self) -> &str;
    fn supports(&self, file: &FileRecord) -> bool;
    fn extract(&self, file: &FileRecord, cancel: &CancelToken) -> TrantorResult<ExtractedDocument>;
}

/// Local embedding model (owned by `trantor-embed`).
pub trait Embedder: Send + Sync {
    fn model_id(&self) -> &str;
    fn dimension(&self) -> usize;
    fn embed_batch(&self, texts: &[String]) -> TrantorResult<Vec<Vec<f32>>>;
}

/// Read side of the index used by search (implemented by `trantor-storage`).
pub trait SearchRepository: Send + Sync {
    fn find(&self, request: &SearchRequest, cancel: &CancelToken) -> TrantorResult<SearchPage>;
}

/// A scan generation in progress for one root, returned by
/// [`RootRepository::begin_scan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanSession {
    pub root_id: RootId,
    /// Generation stamped on every file seen by this scan.
    pub generation: u64,
    /// True when an interrupted scan of this generation is being resumed.
    pub resumed: bool,
    /// Opaque enumerator checkpoint saved by the interrupted scan, if any.
    pub checkpoint: Option<String>,
}

/// Result of persisting one batch of discovered files.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpsertOutcome {
    /// Newly created records.
    pub inserted: Vec<FileId>,
    /// Existing records whose size, timestamps or identity changed; their
    /// content-derived data is stale and must be re-queued.
    pub changed: Vec<FileId>,
    /// Existing records found at a new path (matched by stable identity, or
    /// a case-only rename). Unless also listed in `changed`, content is
    /// unchanged and nothing needs re-extracting.
    pub renamed: Vec<FileId>,
    /// Records seen again with no change.
    pub unchanged: u64,
}

/// One entry in a file's path history (`file_locations`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathChange {
    pub path: PathBuf,
    pub from: Timestamp,
    /// `None` for the current location.
    pub to: Option<Timestamp>,
}

/// File counts by state, for coverage reporting (SPEC UC-10). Files of an
/// offline root are counted as `offline`, whatever their stored state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Coverage {
    pub present: u64,
    pub missing: u64,
    pub offline: u64,
    pub excluded: u64,
    pub unreadable: u64,
}

impl Coverage {
    #[must_use]
    pub fn total(&self) -> u64 {
        self.present + self.missing + self.offline + self.excluded + self.unreadable
    }
}

/// Persistent scan roots and their scan generations (implemented by
/// `trantor-storage`).
pub trait RootRepository: Send + Sync {
    /// Persist a newly approved root. Refused with `InvalidInput` if it equals,
    /// contains or is inside an existing root (ADR-0007: no overlapping roots).
    fn add_root(&self, root: NewRoot) -> TrantorResult<ScanRoot>;
    /// `NotFound` if the root does not exist.
    fn root(&self, id: RootId) -> TrantorResult<ScanRoot>;
    fn roots(&self) -> TrantorResult<Vec<ScanRoot>>;
    fn update_policy(&self, id: RootId, policy: &RootPolicy) -> TrantorResult<()>;
    /// Record a lifecycle change (pause, offline, inaccessible...). Never
    /// touches file rows: offline is derived from the root at query time.
    fn set_root_state(&self, id: RootId, state: RootState) -> TrantorResult<()>;
    /// Delete the root and all of its index data. Source files are untouched.
    fn forget_root(&self, id: RootId) -> TrantorResult<()>;

    /// Start a scan, or resume the unfinished one, and mark the root
    /// `Scanning`. Refused with `Offline` if the root is offline.
    fn begin_scan(&self, id: RootId) -> TrantorResult<ScanSession>;
    /// Store an enumerator checkpoint so an interrupted scan can resume.
    fn save_scan_checkpoint(
        &self,
        id: RootId,
        generation: u64,
        checkpoint: &str,
    ) -> TrantorResult<()>;
    /// Finish a scan that enumerated the whole root: files not seen in this
    /// generation become `Missing`, the root becomes `Idle`. Returns how many
    /// files were marked missing. Must only be called for a completed walk
    /// ([`ScanSummary::completed`]).
    fn complete_scan(&self, id: RootId, generation: u64) -> TrantorResult<u64>;
}

/// Persistent file records (implemented by `trantor-storage`).
pub trait FileRepository: Send + Sync {
    /// Insert or update a batch of files seen by scan `generation` of `root`,
    /// in one transaction. Renames are detected by stable identity.
    fn upsert_discovered(
        &self,
        root: RootId,
        generation: u64,
        batch: &[DiscoveredFile],
    ) -> TrantorResult<UpsertOutcome>;
    /// `NotFound` if the file does not exist.
    fn file(&self, id: FileId) -> TrantorResult<FileRecord>;
    fn file_by_path(&self, path: &Path) -> TrantorResult<Option<FileRecord>>;
    /// Path history, oldest first, ending with the current location.
    fn path_history(&self, id: FileId) -> TrantorResult<Vec<PathChange>>;
    /// Counts for one root, or all roots when `None`.
    fn coverage(&self, root: Option<RootId>) -> TrantorResult<Coverage>;
}

/// Durable, deduplicated job queue with leases (implemented by
/// `trantor-storage`). Delivery is at-least-once: a worker that dies loses its
/// lease and the job is handed out again, so job handlers must be idempotent.
pub trait JobQueue: Send + Sync {
    /// Queue a job, deduplicated by [`JobKind::dedupe_key`]. Re-enqueueing a
    /// queued job raises its priority; a finished job is queued again; a
    /// running job is re-run once it completes.
    fn enqueue(&self, kind: &JobKind, priority: i32) -> TrantorResult<JobId>;
    /// Lease the highest-priority runnable job, if any. Jobs whose lease has
    /// expired are runnable again.
    fn lease(&self, owner: &str, lease_for: Duration) -> TrantorResult<Option<JobRecord>>;
    /// Extend a lease. `Busy` if the lease was lost to another worker.
    fn renew_lease(&self, id: JobId, owner: &str, lease_for: Duration) -> TrantorResult<()>;
    fn save_job_checkpoint(&self, id: JobId, owner: &str, checkpoint: &str) -> TrantorResult<()>;
    fn complete(&self, id: JobId, owner: &str) -> TrantorResult<()>;
    /// Record a failure. Retryable errors are re-queued with backoff until
    /// `max_attempts`; returns the job's new status.
    fn fail(&self, id: JobId, owner: &str, error: &TrantorError) -> TrantorResult<JobStatus>;
    fn cancel(&self, id: JobId) -> TrantorResult<()>;
    /// `NotFound` if the job does not exist.
    fn job(&self, id: JobId) -> TrantorResult<JobRecord>;
    fn job_counts(&self) -> TrantorResult<JobCounts>;
}

/// Static implementation status of a feature crate, surfaced by `doctor` so
/// stubs are never presented as working features.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrateStatus {
    pub name: &'static str,
    /// Roadmap phase that delivers the crate's first real functionality.
    pub phase: u8,
    pub implemented: bool,
}
