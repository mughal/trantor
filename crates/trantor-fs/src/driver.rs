//! The whole scan of one root: volume check, begin or resume the scan
//! generation, walk with checkpoints, and complete it only if the walk saw
//! everything (ADR-0007 §6).

use crate::walker::{Scanner, WalkEnd, check_root_allowed, decode_checkpoint};
use trantor_domain::ports::{DiscoverySink, RootRepository, ScanSession, ScanSummary};
use trantor_domain::{CancelToken, ErrorKind, RootId, RootState, TrantorError, TrantorResult};

/// How [`Scanner::scan_root`] ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOutcome {
    /// Walk finished; files not seen were marked missing.
    Completed,
    /// Cancelled (pause, shutdown); the next scan resumes this generation.
    Cancelled,
    /// The root's folder is not reachable; the root is now `Offline` and no
    /// file was marked missing.
    Offline,
}

/// Result of [`Scanner::scan_root`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanReport {
    pub root_id: RootId,
    /// Scan generation used; `None` if the scan never started (offline).
    pub generation: Option<u64>,
    /// True if an interrupted scan was resumed from its checkpoint.
    pub resumed: bool,
    pub outcome: ScanOutcome,
    /// Counts for this run only (a resumed run does not recount earlier work).
    pub summary: ScanSummary,
    /// Files marked missing by `complete_scan` (0 unless completed).
    pub marked_missing: u64,
}

impl Scanner {
    /// Scan one root end to end:
    ///
    /// 1. Refuse paused roots and network roots without the opt-in.
    /// 2. If the folder is unreachable, mark the root `Offline` and stop
    ///    without touching file rows. If an offline root is reachable again,
    ///    bring it back before scanning.
    /// 3. `begin_scan` (new generation, or resume the unfinished one), walk
    ///    from the checkpoint, saving a checkpoint after every stored batch.
    /// 4. `complete_scan` only for a walk that finished; a cancelled walk
    ///    leaves the root `Idle` with the generation open, a vanished root
    ///    becomes `Offline`.
    ///
    /// `make_sink` builds the sink for the session, e.g.
    /// `|s| store.scan_sink(s)`.
    pub fn scan_root<S, F>(
        &self,
        roots: &dyn RootRepository,
        make_sink: F,
        root_id: RootId,
        cancel: &CancelToken,
    ) -> TrantorResult<ScanReport>
    where
        S: DiscoverySink,
        F: FnOnce(&ScanSession) -> S,
    {
        let root = roots.root(root_id)?;
        if root.state == RootState::Paused {
            return Err(TrantorError::new(
                ErrorKind::InvalidInput,
                format!("root {root_id} is paused; resume it before scanning"),
            ));
        }
        check_root_allowed(&root)?;
        let not_started = |outcome| ScanReport {
            root_id,
            generation: None,
            resumed: false,
            outcome,
            summary: ScanSummary::default(),
            marked_missing: 0,
        };
        if !root.path.is_dir() {
            if root.state != RootState::Offline {
                roots.set_root_state(root_id, RootState::Offline)?;
            }
            return Ok(not_started(ScanOutcome::Offline));
        }
        if matches!(root.state, RootState::Offline | RootState::Inaccessible) {
            roots.set_root_state(root_id, RootState::Idle)?;
        }

        let session = roots.begin_scan(root_id)?;
        let generation = session.generation;
        let sink = make_sink(&session);
        let save = |cp: &str| roots.save_scan_checkpoint(root_id, generation, cp);
        let resume = session.checkpoint.as_deref().and_then(decode_checkpoint);
        let walked = self.run(&root, resume, &sink, Some(&save), cancel);
        let mut report = ScanReport {
            root_id,
            generation: Some(generation),
            resumed: session.resumed,
            outcome: ScanOutcome::Cancelled,
            summary: ScanSummary::default(),
            marked_missing: 0,
        };
        let walked = match walked {
            Ok(w) => w,
            Err(e) if e.kind == ErrorKind::Offline => {
                roots.set_root_state(root_id, RootState::Offline)?;
                report.outcome = ScanOutcome::Offline;
                return Ok(report);
            }
            Err(e) => {
                // Leave the generation open so the next scan resumes; don't
                // leave the root shown as "scanning".
                let _ = roots.set_root_state(root_id, RootState::Idle);
                return Err(e);
            }
        };
        report.summary = walked.summary;
        match walked.end {
            WalkEnd::Completed => {
                report.marked_missing = roots.complete_scan(root_id, generation)?;
                report.outcome = ScanOutcome::Completed;
            }
            WalkEnd::Cancelled => {
                roots.set_root_state(root_id, RootState::Idle)?;
                report.outcome = ScanOutcome::Cancelled;
            }
            WalkEnd::RootLost => {
                roots.set_root_state(root_id, RootState::Offline)?;
                report.outcome = ScanOutcome::Offline;
            }
        }
        Ok(report)
    }
}
