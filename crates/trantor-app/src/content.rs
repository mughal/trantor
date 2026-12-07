//! Background document text extraction (Phase 2).
//!
//! The indexer thread runs [`extract_batch`] whenever no scan job is
//! waiting. Work comes from the `files` table itself (documents of a
//! supported type whose `extract_status` is still `pending`), so it survives
//! restarts and needs no per-file jobs. Each file is read once, hashed and
//! parsed by `trantor-extract`, and stored with its chunks in one
//! transaction; a file that changed while being read is left for the next
//! scan. Every outcome is recorded on the file (extracted, unsupported,
//! encrypted, skipped or failed with a reason), so nothing is silently
//! dropped and nothing is retried in a loop.

use trantor_domain::ports::RootRepository;
use trantor_domain::{CancelToken, ErrorKind, RootId, TrantorError, TrantorResult};
use trantor_extract::{Extraction, Limits, SUPPORTED_EXTENSIONS};
use trantor_storage::{ContentMeta, ExtractOutcome, NewExtraction, Store};

/// Files taken from the work list per batch.
pub const BATCH: u32 = 32;

/// Outcome counts of one batch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatchReport {
    pub extracted: u32,
    pub not_extracted: u32,
    /// Saves refused because the file changed meanwhile.
    pub stale: u32,
}

impl BatchReport {
    #[must_use]
    pub fn processed(&self) -> u32 {
        self.extracted + self.not_extracted + self.stale
    }
}

/// Extract up to [`BATCH`] waiting documents. `stop` is polled between
/// files (pause, shutdown, a scan request); `cancel` stops a long parse.
/// `on_file` gets each file name before it is read (progress display).
pub fn extract_batch(
    store: &Store,
    cancel: &CancelToken,
    stop: &dyn Fn() -> bool,
    on_file: &dyn Fn(&str),
) -> TrantorResult<BatchReport> {
    let files = store.pending_extraction(SUPPORTED_EXTENSIONS, BATCH)?;
    let mut report = BatchReport::default();
    let mut limits_for: Option<(RootId, Limits)> = None;
    for file in files {
        if stop() || cancel.is_cancelled() {
            break;
        }
        let limits = match limits_for {
            Some((r, l)) if r == file.root_id => l,
            _ => {
                let l = root_limits(store, file.root_id)?;
                limits_for = Some((file.root_id, l));
                l
            }
        };
        let name = file.path.file_name().map_or_else(
            || file.display_path.clone(),
            |n| n.to_string_lossy().into_owned(),
        );
        on_file(&name);
        let ext = file.extension.clone().unwrap_or_default();
        // A parser bug on one document must not take down the background
        // reader (it would stop all indexing with no message): record it
        // as a failed read for that file and go on.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            trantor_extract::extract_path(&file.path, &ext, &limits, cancel)
        }))
        .unwrap_or_else(|_| {
            Err(TrantorError::new(
                ErrorKind::Internal,
                "the document reader crashed on this file",
            ))
        });
        match result {
            Ok(x) => {
                if store.save_extraction(&file, &to_new(x))? {
                    report.extracted += 1;
                } else {
                    report.stale += 1;
                }
            }
            Err(e) if e.kind == ErrorKind::Cancelled => break,
            Err(e) => {
                let (outcome, reason) = classify(e.kind, &e.message);
                if store.mark_extraction(&file, outcome, &reason)? {
                    report.not_extracted += 1;
                } else {
                    report.stale += 1;
                }
            }
        }
    }
    Ok(report)
}

fn root_limits(store: &Store, root: RootId) -> TrantorResult<Limits> {
    let policy = store.root(root)?.policy;
    Ok(Limits {
        max_file_bytes: policy.max_content_bytes,
        ..Limits::default()
    })
}

fn to_new(x: Extraction) -> NewExtraction {
    NewExtraction {
        content_hash: x.content_hash,
        extractor: x.document.extractor,
        extractor_version: x.document.extractor_version,
        chunker_version: trantor_extract::EXTRACTION_VERSION,
        warnings: x.document.warnings,
        meta: ContentMeta {
            pages: x.summary.pages,
            slides: x.summary.slides,
            sheets: x.summary.sheets,
            words: x.summary.words,
            title: x.summary.title,
        },
        chunks: x.document.chunks,
    }
}

/// Map an extraction error to a stored outcome and a short, user-facing
/// reason (never document text).
fn classify(kind: ErrorKind, message: &str) -> (ExtractOutcome, String) {
    match kind {
        ErrorKind::Unsupported => (ExtractOutcome::Unsupported, message.to_owned()),
        ErrorKind::Encrypted => (
            ExtractOutcome::Encrypted,
            "password-protected; name and details are still searchable".to_owned(),
        ),
        ErrorKind::LimitExceeded => (ExtractOutcome::Skipped, message.to_owned()),
        ErrorKind::AccessDenied => (ExtractOutcome::Failed, "access denied".to_owned()),
        ErrorKind::Busy => (
            ExtractOutcome::Failed,
            "file is locked by another program".to_owned(),
        ),
        ErrorKind::NotFound => (ExtractOutcome::Failed, "file disappeared".to_owned()),
        _ => (ExtractOutcome::Failed, truncate(message, 200)),
    }
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &s[..cut])
}
