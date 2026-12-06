//! Running one scan of one root against the index, and the walker seam
//! between `trantor-app` and the filesystem scanner.
//!
//! [`RootWalker`] mirrors `trantor_fs::Scanner::walk_session`; [`FsWalker`]
//! adapts the real scanner, and tests can substitute their own walker.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use trantor_domain::ports::{DiscoverySink, RootRepository, ScanSession, ScanSummary};
use trantor_domain::{
    CancelToken, DiscoveredFile, ErrorKind, RootId, RootState, ScanRoot, TrantorError,
    TrantorResult,
};
use trantor_storage::Store;

/// Persists checkpoints for an in-progress scan.
pub type CheckpointFn<'a> = dyn Fn(&str) -> TrantorResult<()> + 'a;

/// Enumerates a root for one scan session, resuming after
/// `session.checkpoint` when the walker supports it.
pub trait RootWalker: Send + Sync {
    /// Human-readable name for diagnostics.
    fn name(&self) -> &'static str;

    fn walk_session(
        &self,
        root: &ScanRoot,
        session: &ScanSession,
        sink: &dyn DiscoverySink,
        checkpoint: &CheckpointFn<'_>,
        cancel: &CancelToken,
    ) -> TrantorResult<ScanSummary>;
}

/// The walker used by default: the `trantor-fs` scanner. `denied` folders
/// (Trantor's own data directory) are never entered.
#[must_use]
pub fn default_walker(denied: Vec<PathBuf>) -> Box<dyn RootWalker> {
    Box::new(FsWalker::new(trantor_fs::ScanOptions {
        denied_paths: denied,
        ..trantor_fs::ScanOptions::default()
    }))
}

/// What happened during one scan call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanReport {
    pub root_id: RootId,
    pub generation: u64,
    pub resumed: bool,
    pub summary: ScanSummary,
    /// Files newly marked missing (only when the walk completed).
    pub marked_missing: u64,
}

/// Live progress of the scan in progress, readable from another thread.
#[derive(Debug, Default)]
pub struct ScanProgress {
    pub discovered: AtomicU64,
}

/// Sink wrapper that counts files and reports liveness to the caller.
struct CountingSink<'a> {
    inner: &'a dyn DiscoverySink,
    progress: &'a ScanProgress,
    on_batch: &'a (dyn Fn() + Sync),
}

impl DiscoverySink for CountingSink<'_> {
    fn accept_batch(&self, batch: Vec<DiscoveredFile>) -> TrantorResult<()> {
        let n = batch.len() as u64;
        self.inner.accept_batch(batch)?;
        self.progress.discovered.fetch_add(n, Ordering::Relaxed);
        (self.on_batch)();
        Ok(())
    }
}

/// Scan `root_id` once: checks the folder is reachable, begins (or resumes)
/// a scan generation, walks, and completes the generation only if the walk
/// covered the whole root. Cancelling leaves the generation open so the
/// next call resumes it.
pub fn scan_root(
    store: &Store,
    walker: &dyn RootWalker,
    root_id: RootId,
    cancel: &CancelToken,
    progress: &ScanProgress,
    on_batch: &(dyn Fn() + Sync),
) -> TrantorResult<ScanReport> {
    let root = store.root(root_id)?;
    if !root.path.is_dir() {
        // Never turn a disconnected drive into mass "missing" (ADR-0007 §6).
        if root.state != RootState::Offline {
            store.set_root_state(root_id, RootState::Offline)?;
        }
        return Err(TrantorError::new(
            ErrorKind::Offline,
            format!(
                "{} is not reachable; its files are kept and shown as offline",
                root.path.display()
            ),
        ));
    }
    if root.state == RootState::Offline {
        store.set_root_state(root_id, RootState::Idle)?;
    }
    let session = store.begin_scan(root_id)?;
    let root = store.root(root_id)?;
    let sink = store.scan_sink(&session);
    let counting = CountingSink {
        inner: &sink,
        progress,
        on_batch,
    };
    let checkpoint = |cp: &str| store.save_scan_checkpoint(root_id, session.generation, cp);
    let result = walker.walk_session(&root, &session, &counting, &checkpoint, cancel);
    let summary = match result {
        Ok(s) => s,
        Err(e) => {
            // Leave the generation open for resume, but don't leave the root
            // looking busy.
            let _ = store.set_root_state(root_id, RootState::Idle);
            return Err(e);
        }
    };
    let marked_missing = if summary.completed {
        store.complete_scan(root_id, session.generation)?
    } else if !root.path.is_dir() {
        // The folder went away mid-walk: offline, nothing marked missing.
        store.set_root_state(root_id, RootState::Offline)?;
        0
    } else {
        // Cancelled (pause, shutdown). The open generation keeps results
        // flagged incomplete until a later scan finishes it.
        store.set_root_state(root_id, RootState::Idle)?;
        0
    };
    Ok(ScanReport {
        root_id,
        generation: session.generation,
        resumed: session.resumed,
        summary,
        marked_missing,
    })
}

/// [`RootWalker`] over the `trantor-fs` scanner (ADR-0007 rules, resumable
/// checkpoints, stable identities for rename detection).
#[derive(Debug, Clone, Default)]
pub struct FsWalker {
    scanner: trantor_fs::Scanner,
}

impl FsWalker {
    #[must_use]
    pub fn new(options: trantor_fs::ScanOptions) -> Self {
        Self {
            scanner: trantor_fs::Scanner::new(options),
        }
    }
}

impl RootWalker for FsWalker {
    fn name(&self) -> &'static str {
        "trantor-fs scanner"
    }

    fn walk_session(
        &self,
        root: &ScanRoot,
        session: &ScanSession,
        sink: &dyn DiscoverySink,
        checkpoint: &CheckpointFn<'_>,
        cancel: &CancelToken,
    ) -> TrantorResult<ScanSummary> {
        self.scanner
            .walk_session(root, session, sink, checkpoint, cancel)
    }
}
