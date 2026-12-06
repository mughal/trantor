//! Port traits implemented by feature crates and consumed by `trantor-app`.
//!
//! These are the Phase 0 contract versions of the conceptual interfaces in
//! `SPEC.md` §4.1. They are deliberately synchronous; long operations take a
//! [`CancelToken`] and report through sinks with bounded batches.

use crate::{
    CancelToken, ChunkRecord, EventEnvelope, FileRecord, ScanRoot, SearchPage, SearchRequest,
    TrantorResult,
};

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

/// Receives batches of discovered file records. Implementations persist each
/// batch before returning so scans are resumable.
pub trait DiscoverySink: Send + Sync {
    fn accept_batch(&self, batch: Vec<FileRecord>) -> TrantorResult<()>;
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

/// Static implementation status of a feature crate, surfaced by `doctor` so
/// stubs are never presented as working features.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CrateStatus {
    pub name: &'static str,
    /// Roadmap phase that delivers the crate's first real functionality.
    pub phase: u8,
    pub implemented: bool,
}
