//! Exact duplicates: background content hashing and per-type counts.
//!
//! The indexer thread runs [`hash_batch`] when no scan is waiting. Only
//! files that share their size with another file are read (a file with a
//! unique size cannot have a copy), smallest first, in 1 MiB chunks with the
//! stop flag polled between chunks, so pause and shutdown are honoured even
//! inside a large video. A file is hashed only if its size and modification
//! time are the same before and after reading; otherwise it is left for the
//! next scan. Unreadable files are recorded once and not retried until they
//! change. Nothing is ever deleted or moved.

use crate::browse::{CategoryCounts, FileCategory};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::time::{Duration, Instant};
use trantor_domain::{ErrorKind, FileRecord, TrantorError, TrantorResult};
use trantor_storage::{DuplicateRow, Store};

/// Files taken from the work list per batch.
pub const BATCH: u32 = 64;
/// A batch stops taking new files after this long, so a scan request or
/// pause is picked up quickly.
const BATCH_TIME: Duration = Duration::from_secs(3);
const CHUNK: usize = 1 << 20;

/// Outcome counts of one batch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HashReport {
    pub hashed: u32,
    pub failed: u32,
    /// Changed since the scan or while being read: left for the next scan.
    pub stale: u32,
}

impl HashReport {
    #[must_use]
    pub fn processed(&self) -> u32 {
        self.hashed + self.failed + self.stale
    }
}

/// Hash up to [`BATCH`] waiting files. `stop` is polled between files and
/// between chunks of one file.
pub fn hash_batch(store: &Store, stop: &dyn Fn() -> bool) -> TrantorResult<HashReport> {
    let started = Instant::now();
    let mut report = HashReport::default();
    for file in store.pending_hash(BATCH)? {
        if stop() || started.elapsed() >= BATCH_TIME {
            break;
        }
        match hash_file(&file, stop) {
            Ok(Some(hash)) => {
                if store.save_hash(&file, &hash)? {
                    report.hashed += 1;
                } else {
                    report.stale += 1;
                }
            }
            // Interrupted by pause/shutdown: try again later.
            Ok(None) => break,
            Err(e) => {
                let reason = match e.kind {
                    ErrorKind::AccessDenied => "access denied".to_owned(),
                    ErrorKind::NotFound => "file disappeared".to_owned(),
                    ErrorKind::Busy => "file is locked by another program".to_owned(),
                    _ => e.message,
                };
                if store.mark_hash_failed(&file, &reason)? {
                    report.failed += 1;
                } else {
                    report.stale += 1;
                }
            }
        }
    }
    Ok(report)
}

/// SHA-256 of the file's bytes, `Ok(None)` when `stop` interrupted the read.
/// Fails with `Busy` when the file changed since the scan or while it was
/// being read.
pub fn hash_file(file: &FileRecord, stop: &dyn Fn() -> bool) -> TrantorResult<Option<[u8; 32]>> {
    let mut f = std::fs::File::open(&file.path)?;
    let before = f.metadata()?;
    if before.len() != file.size_bytes {
        return Err(changed());
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    let mut read = 0u64;
    loop {
        if stop() {
            return Ok(None);
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        read += n as u64;
        hasher.update(&buf[..n]);
    }
    let after = std::fs::metadata(&file.path)?;
    if read != before.len()
        || after.len() != before.len()
        || after.modified().ok() != before.modified().ok()
    {
        return Err(changed());
    }
    Ok(Some(hasher.finalize().into()))
}

fn changed() -> TrantorError {
    TrantorError::new(ErrorKind::Busy, "file changed while being checked")
}

/// Duplicate sets and the files in them, for one file type or overall.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DuplicateStat {
    /// Distinct contents that exist two or more times.
    pub sets: u64,
    /// Files in those sets (every copy, including the first).
    pub files: u64,
    /// Bytes that removing the extra copies would free.
    pub extra_bytes: u64,
}

impl DuplicateStat {
    fn add_set(&mut self, files: u64, size: u64) {
        self.sets += 1;
        self.files += files;
        self.extra_bytes += files.saturating_sub(1) * size;
    }
}

/// Duplicate statistics per dashboard tile, plus overall.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DuplicateCounts {
    pub by_category: HashMap<FileCategory, DuplicateStat>,
    /// Sets formed across all file types.
    pub all: DuplicateStat,
    /// Files still waiting to be checked; counts grow until this is 0.
    pub pending: u64,
}

impl DuplicateCounts {
    #[must_use]
    pub fn get(&self, c: FileCategory) -> DuplicateStat {
        self.by_category.get(&c).copied().unwrap_or_default()
    }

    /// Fold storage rows into per-type and overall statistics. Within a
    /// type, a set counts only when two or more of its copies are of that
    /// type (`photo.jpg` and `photo.jpg.bak` form a set overall, not under
    /// Images), matching what the type's duplicate list shows.
    #[must_use]
    pub fn from_rows(rows: &[DuplicateRow]) -> Self {
        let mut overall: HashMap<[u8; 32], (u64, u64)> = HashMap::new();
        let mut typed: HashMap<([u8; 32], FileCategory), u64> = HashMap::new();
        for r in rows {
            let e = overall.entry(r.hash).or_insert((0, r.size));
            e.0 += r.files;
            *typed
                .entry((r.hash, FileCategory::of_extension(r.ext.as_deref())))
                .or_default() += r.files;
        }
        let mut out = Self::default();
        for (files, size) in overall.values() {
            if *files > 1 {
                out.all.add_set(*files, *size);
            }
        }
        for ((hash, c), files) in typed {
            if files > 1 {
                let size = overall.get(&hash).map_or(0, |v| v.1);
                out.by_category.entry(c).or_default().add_set(files, size);
            }
        }
        out
    }

    /// Duplicate files per type as [`CategoryCounts`] (for totals).
    #[must_use]
    pub fn files_by_category(&self) -> CategoryCounts {
        let mut c = CategoryCounts::default();
        for (k, v) in &self.by_category {
            c.add(*k, v.files);
        }
        c
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(h: u8, ext: &str, files: u64, size: u64) -> DuplicateRow {
        DuplicateRow {
            hash: [h; 32],
            ext: Some(ext.to_owned()),
            files,
            size,
        }
    }

    #[test]
    fn storage_reads_only_content_skips_the_scanner_allows() {
        use trantor_fs::reasons;
        let mut ours = trantor_storage::HASHABLE_SKIP_REASONS.to_vec();
        ours.sort_unstable();
        let mut fs = vec![reasons::NOT_CONTENT_TYPE, reasons::TOO_LARGE];
        fs.sort_unstable();
        assert_eq!(ours, fs);
    }

    #[test]
    fn sets_fold_by_type_and_overall() {
        let c = DuplicateCounts::from_rows(&[
            row(1, "jpg", 3, 100),
            row(2, "pdf", 2, 1000),
            // One jpg and one bak copy: a set overall, not an Images set.
            row(3, "jpg", 1, 10),
            row(3, "bak", 1, 10),
        ]);
        assert_eq!(
            c.get(FileCategory::Images),
            DuplicateStat {
                sets: 1,
                files: 3,
                extra_bytes: 200
            }
        );
        assert_eq!(c.get(FileCategory::Pdfs).sets, 1);
        assert_eq!(c.get(FileCategory::Others), DuplicateStat::default());
        assert_eq!(
            c.all,
            DuplicateStat {
                sets: 3,
                files: 7,
                extra_bytes: 200 + 1000 + 10
            }
        );
    }
}
