//! Exact duplicates: background content hashing and per-type counts.
//!
//! The indexer thread runs [`hash_batch`] when no scan is waiting. Only
//! files that share their size with another file are read (a file with a
//! unique size cannot have a copy), smallest first, in 1 MiB chunks with the
//! stop flag polled between chunks, so pause and shutdown are honoured even
//! inside a large video. A file is hashed only if its size and modification
//! time are the same before and after reading; otherwise it is left for the
//! next scan. Unreadable files are recorded once and not retried until they
//! change. Hashing never deletes or moves anything.
//!
//! Also here: reading a SHA-256 the user typed ([`parse_sha256`]), and
//! [`recycle_copies`], the only code in Trantor that removes a file. It
//! runs only when the user picked a copy to keep and confirmed, re-reads
//! the kept copy and every copy to remove right before acting, and sends
//! files to the Recycle Bin, never deleting them outright.

use crate::browse::{CategoryCounts, FileCategory};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use trantor_domain::{ErrorKind, FileId, FileRecord, HashState, TrantorError, TrantorResult};
use trantor_storage::{DuplicateRow, HashScope, Store};

/// Setting key: hash every file, not only files that share their size with
/// another, so a search by hash can find any file. Off unless the user
/// turns it on.
pub const HASH_EVERY_FILE_SETTING: &str = "duplicates.hash_every_file";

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
    hash_batch_in(store, HashScope::SameSizeOnly, stop)
}

/// Like [`hash_batch`] over the files of `scope`.
pub fn hash_batch_in(
    store: &Store,
    scope: HashScope,
    stop: &dyn Fn() -> bool,
) -> TrantorResult<HashReport> {
    let started = Instant::now();
    let mut report = HashReport::default();
    for file in store.pending_hash_in(scope, BATCH)? {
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

/// Lowercase hex of a hash.
#[must_use]
pub fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// Strip a leading algorithm label ("sha256:", "SHA-256 ") and spaces, as
/// tools print them. Returns the remaining characters.
fn bare_hex(text: &str) -> String {
    let t = text.trim();
    let lower = t.to_ascii_lowercase();
    let rest = ["sha-256", "sha256", "sha-1", "sha1", "md5"]
        .iter()
        .find_map(|p| lower.strip_prefix(p).map(|r| &t[t.len() - r.len()..]))
        .map_or(t, |r| r.trim_start_matches([':', '=', ' ', '\t']));
    rest.chars().filter(|c| !c.is_whitespace()).collect()
}

/// The SHA-256 in `text`, if `text` is one: 64 hex digits, any case,
/// optionally labelled ("sha256: …") or spaced.
#[must_use]
pub fn parse_sha256(text: &str) -> Option<[u8; 32]> {
    let hex = bare_hex(text);
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// The name of another common hash `text` looks like ("MD5", "SHA-1",
/// "SHA-512"), which Trantor does not keep, so search can say so.
#[must_use]
pub fn other_hash_kind(text: &str) -> Option<&'static str> {
    let hex = bare_hex(text);
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match hex.len() {
        32 => Some("MD5"),
        40 => Some("SHA-1"),
        128 => Some("SHA-512"),
        _ => None,
    }
}

/// What is known about one file's SHA-256, for the preview pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HashLookup {
    /// Lowercase hex SHA-256.
    Known(String),
    /// Being calculated now (on request).
    Computing,
    /// Not calculated yet; [`crate::AppCommands::compute_hash`] can.
    NotYet,
    /// Reading it failed; why.
    Failed(String),
    /// Trantor does not read this file (cloud-only placeholder, offline
    /// drive, excluded, missing); why.
    Unavailable(String),
}

/// Outcome of sending duplicate copies to the Recycle Bin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RecycleReport {
    /// Copies moved to the Recycle Bin.
    pub recycled: u32,
    /// Their size in bytes.
    pub freed_bytes: u64,
    /// Copies left alone, with the reason.
    pub skipped: Vec<(PathBuf, String)>,
}

/// Progress of [`crate::AppCommands::recycle_duplicates`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RecycleStatus {
    #[default]
    Idle,
    /// Copies handled so far, of `total`.
    Running {
        done: u32,
        total: u32,
    },
    Done(RecycleReport),
    /// Nothing was removed; why.
    Failed(String),
}

/// Move the copies `remove` of the file `keep` to the Recycle Bin with
/// `trash`. Safety rules, all checked right before acting:
///
/// * `keep` is present, readable, and its bytes still have the hash the
///   index has for it (else nothing at all is removed);
/// * each copy has that same hash in the index, is not `keep` itself or
///   another name of the same file (a hard link), still exists, and its
///   bytes, read again now, still have that hash;
/// * `keep` still exists before each removal.
///
/// A copy failing a check is skipped with the reason. `progress` is told
/// how many copies were handled; `stop` (shutdown) ends the run early.
/// Removed copies are marked missing in the index at once.
pub fn recycle_copies(
    store: &Store,
    keep: FileId,
    remove: &[FileId],
    trash: &dyn Fn(&Path) -> Result<(), String>,
    progress: &dyn Fn(u32),
    stop: &dyn Fn() -> bool,
) -> TrantorResult<RecycleReport> {
    let invalid = |m: &str| TrantorError::new(ErrorKind::InvalidInput, m);
    let kept = store
        .hashable_file(keep)?
        .ok_or_else(|| invalid("The copy to keep is not available, so nothing was removed."))?;
    let HashState::Hashed(want) = &kept.content_hash else {
        return Err(invalid(
            "The copy to keep has not been checked yet, so nothing was removed.",
        ));
    };
    match hash_file(&kept, stop) {
        Ok(Some(h)) if to_hex(&h) == *want => {}
        Ok(None) => return Ok(RecycleReport::default()),
        Ok(Some(_)) | Err(_) => {
            return Err(invalid(
                "The copy to keep changed since it was checked, so nothing was removed. \
                 Its folder will be checked again.",
            ));
        }
    }
    let mut report = RecycleReport::default();
    let mut seen = Vec::new();
    for (n, id) in remove.iter().enumerate() {
        if stop() {
            break;
        }
        progress(u32::try_from(n).unwrap_or(u32::MAX));
        if *id == keep || seen.contains(id) {
            continue;
        }
        seen.push(*id);
        let Some(copy) = store.hashable_file(*id)? else {
            report
                .skipped
                .push((PathBuf::new(), "no longer available".to_owned()));
            continue;
        };
        let mut skip = |why: &str| report.skipped.push((copy.path.clone(), why.to_owned()));
        if copy.content_hash != kept.content_hash {
            skip("not an identical copy");
            continue;
        }
        if copy.path == kept.path || (copy.identity.is_some() && copy.identity == kept.identity) {
            skip("it is the same file as the copy kept (another name for it)");
            continue;
        }
        if !kept.path.exists() {
            skip("the copy to keep is gone, so this one was left");
            continue;
        }
        match hash_file(&copy, stop) {
            Ok(Some(h)) if to_hex(&h) == *want => {}
            Ok(None) => break,
            Ok(Some(_)) | Err(_) => {
                skip("it changed since it was checked");
                continue;
            }
        }
        match trash(&copy.path) {
            Ok(()) => {
                store.mark_file_removed(copy.id)?;
                report.recycled += 1;
                report.freed_bytes += copy.size_bytes;
            }
            Err(e) => skip(&format!("could not move it to the Recycle Bin: {e}")),
        }
    }
    progress(u32::try_from(remove.len()).unwrap_or(u32::MAX));
    Ok(report)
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
    fn sha256_is_read_from_pasted_text() {
        let h = "E3B0C44298FC1C149AFBF4C8996FB92427AE41E4649B934CA495991B7852B855";
        let want = parse_sha256(h).expect("plain");
        assert_eq!(to_hex(&want), h.to_lowercase());
        assert_eq!(parse_sha256(&format!("sha256: {h}")), Some(want));
        assert_eq!(
            parse_sha256(&format!("SHA-256 {}", h.to_lowercase())),
            Some(want)
        );
        assert_eq!(
            parse_sha256(&format!("  {} {}  ", &h[..32], &h[32..])),
            Some(want)
        );
        assert_eq!(parse_sha256(&h[..63]), None);
        assert_eq!(parse_sha256(&h.replace('E', "g")), None);
        assert_eq!(parse_sha256("budget report 2024"), None);
    }

    #[test]
    fn other_hashes_are_named() {
        assert_eq!(
            other_hash_kind("d41d8cd98f00b204e9800998ecf8427e"),
            Some("MD5")
        );
        assert_eq!(
            other_hash_kind("sha1: da39a3ee5e6b4b0d3255bfef95601890afd80709"),
            Some("SHA-1")
        );
        assert_eq!(other_hash_kind("invoice"), None);
        assert_eq!(other_hash_kind("12345"), None);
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
