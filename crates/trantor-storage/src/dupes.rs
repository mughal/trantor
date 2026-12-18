//! Exact-duplicate detection: the hashing work list and duplicate queries.
//!
//! A file can only have a byte-identical copy if another file has the same
//! size, so only files that share their size with another hashable file are
//! hashed (size-first grouping). Hashes go into `files.content_hash`
//! (SHA-256 of the whole file, the same value extraction stores), which a
//! rescan clears when the file changes, so hashing is incremental: each run
//! picks up only files whose hash is missing.
//!
//! Duplicates follow the same visibility rule as browsing (present or
//! unreadable files of online roots); excluded, missing and offline files
//! never count.

use crate::browse::{ListFilter, where_clause};
use crate::clock::timestamp_to_ns;
use crate::codec::{col_u64, u64_col};
use crate::content::still_current;
use crate::files::{FILE_COLUMNS, row_to_file};
use crate::kinds::TYPE_KEY_SQL;
use crate::store::Store;
use crate::to_err;
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, params};
use trantor_domain::{FileId, FileRecord, RootId, TrantorResult};

/// Scanner skip reasons that only mean "no text extraction" (a file type
/// without an extractor, or larger than the root's content limit). Such
/// files are still read for hashing; every other skip reason (cloud-only
/// placeholder, sensitive name, system file, link, access denied) means the
/// file is never opened. Must match `trantor_fs::reasons`.
pub const HASHABLE_SKIP_REASONS: [&str; 2] =
    ["metadata only: file type", "metadata only: too large"];

/// Files that may be read for hashing: present, non-empty, online root,
/// and no skip reason other than [`HASHABLE_SKIP_REASONS`].
const HASHABLE: &str = "f.size > 0 AND f.state = 'present' AND r.state <> 'offline' \
     AND (f.skip_reason IS NULL OR f.skip_reason IN \
     ('metadata only: file type', 'metadata only: too large'))";

/// Files still waiting for a hash (any size, see [`HashScope::Everything`]).
const NEEDS_ANY_HASH: &str = "f.content_hash IS NULL \
     AND NOT EXISTS (SELECT 1 FROM hash_failures h WHERE h.file_id = f.id)";

/// Files still waiting for a hash that have a same-size partner.
const NEEDS_HASH: &str = "f.content_hash IS NULL \
     AND NOT EXISTS (SELECT 1 FROM hash_failures h WHERE h.file_id = f.id) \
     AND EXISTS (SELECT 1 FROM files g JOIN roots q ON q.id = g.root_id \
         WHERE g.size = f.size AND g.id <> f.id AND g.size > 0 AND g.state = 'present' \
         AND q.state <> 'offline' AND (g.skip_reason IS NULL OR g.skip_reason IN \
         ('metadata only: file type', 'metadata only: too large')))";

/// Which files background hashing covers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum HashScope {
    /// Only files that share their size with another file: enough to find
    /// every exact duplicate while reading as little as possible.
    #[default]
    SameSizeOnly,
    /// Every readable file, so a search by hash can find any file. Reads
    /// every byte once (the user turns this on in Settings).
    Everything,
}

impl HashScope {
    const fn condition(self) -> &'static str {
        match self {
            Self::SameSizeOnly => NEEDS_HASH,
            Self::Everything => NEEDS_ANY_HASH,
        }
    }
}

/// How far hashing has got among the visible files of some roots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HashCoverage {
    /// Visible files with a known hash.
    pub hashed: u64,
    /// Visible files that could be hashed but have no hash yet.
    pub unhashed: u64,
}

/// One `(content, extension)` slice of a duplicate set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateRow {
    pub hash: [u8; 32],
    /// Lowercase extension, `None` when the file has none.
    pub ext: Option<String>,
    /// Files with this content and extension.
    pub files: u64,
    /// Size of one copy, in bytes.
    pub size: u64,
}

/// One page of files that have at least one byte-identical copy.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DuplicatePage {
    /// Ordered by set (most copies first), copies of a set adjacent.
    pub files: Vec<FileRecord>,
    /// Files in all sets matching the filter.
    pub total_files: u64,
    /// Number of sets (distinct contents with two or more files).
    pub total_sets: u64,
    /// Bytes that removing every extra copy would free.
    pub extra_bytes: u64,
}

impl Store {
    /// Up to `limit` files that need a hash for duplicate detection,
    /// smallest first so whole size groups finish early.
    pub fn pending_hash(&self, limit: u32) -> TrantorResult<Vec<FileRecord>> {
        self.pending_hash_in(HashScope::SameSizeOnly, limit)
    }

    /// Like [`Self::pending_hash`] for the given scope.
    pub fn pending_hash_in(&self, scope: HashScope, limit: u32) -> TrantorResult<Vec<FileRecord>> {
        let needs = scope.condition();
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached(&format!(
                    "SELECT {FILE_COLUMNS} FROM files f JOIN roots r ON r.id = f.root_id \
                     WHERE {HASHABLE} AND {needs} ORDER BY f.size, f.id LIMIT ?1"
                ))
                .map_err(to_err)?;
            let mut rows = stmt.query(params![i64::from(limit)]).map_err(to_err)?;
            let mut out = Vec::new();
            while let Some(row) = rows.next().map_err(to_err)? {
                out.push(row_to_file(row)?);
            }
            Ok(out)
        })
    }

    /// How many files still wait for a duplicate-check hash.
    pub fn pending_hash_count(&self) -> TrantorResult<u64> {
        self.pending_hash_count_in(HashScope::SameSizeOnly)
    }

    /// Like [`Self::pending_hash_count`] for the given scope.
    pub fn pending_hash_count_in(&self, scope: HashScope) -> TrantorResult<u64> {
        let needs = scope.condition();
        self.read(|conn| {
            let n: i64 = conn
                .prepare_cached(&format!(
                    "SELECT COUNT(*) FROM files f JOIN roots r ON r.id = f.root_id \
                     WHERE {HASHABLE} AND {needs}"
                ))
                .map_err(to_err)?
                .query_row([], |r| r.get(0))
                .map_err(to_err)?;
            Ok(col_u64(n))
        })
    }

    /// Store the SHA-256 of `file`'s bytes (as it was when read). Returns
    /// `false` and stores nothing if the file changed, vanished or was
    /// excluded meanwhile; the next scan re-queues it.
    pub fn save_hash(&self, file: &FileRecord, hash: &[u8; 32]) -> TrantorResult<bool> {
        let size = u64_col(file.size_bytes)?;
        let mtime = file.modified_at.map(timestamp_to_ns);
        self.write(|tx| {
            if !still_current(tx, file.id, size, mtime)? {
                return Ok(false);
            }
            tx.prepare_cached("UPDATE files SET content_hash = ?2 WHERE id = ?1")
                .map_err(to_err)?
                .execute(params![file.id.0, hash.as_slice()])
                .map_err(to_err)?;
            Ok(true)
        })
    }

    /// Remember that `file` could not be hashed, so it is not retried until
    /// a rescan sees it change. Same staleness rule as [`Self::save_hash`].
    pub fn mark_hash_failed(&self, file: &FileRecord, reason: &str) -> TrantorResult<bool> {
        let now = self.now_ms();
        let size = u64_col(file.size_bytes)?;
        let mtime = file.modified_at.map(timestamp_to_ns);
        self.write(|tx| {
            if !still_current(tx, file.id, size, mtime)? {
                return Ok(false);
            }
            tx.prepare_cached(
                "INSERT INTO hash_failures (file_id, reason, failed_at) VALUES (?1, ?2, ?3) \
                 ON CONFLICT (file_id) DO UPDATE SET reason = excluded.reason, \
                 failed_at = excluded.failed_at",
            )
            .map_err(to_err)?
            .execute(params![file.id.0, reason, now])
            .map_err(to_err)?;
            Ok(true)
        })
    }

    /// `file` if it may be read for hashing on request (present, online,
    /// not a cloud-only placeholder or other never-opened file), else `None`.
    pub fn hashable_file(&self, file: FileId) -> TrantorResult<Option<FileRecord>> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached(&format!(
                    "SELECT {FILE_COLUMNS} FROM files f JOIN roots r ON r.id = f.root_id \
                     WHERE f.id = ?1 AND {HASHABLE}"
                ))
                .map_err(to_err)?;
            let mut rows = stmt.query(params![file.0]).map_err(to_err)?;
            match rows.next().map_err(to_err)? {
                Some(row) => Ok(Some(row_to_file(row)?)),
                None => Ok(None),
            }
        })
    }

    /// Why `file` could not be hashed, if an attempt failed.
    pub fn hash_failure(&self, file: FileId) -> TrantorResult<Option<String>> {
        self.read(|conn| {
            conn.prepare_cached("SELECT reason FROM hash_failures WHERE file_id = ?1")
                .map_err(to_err)?
                .query_row(params![file.0], |r| r.get(0))
                .optional()
                .map_err(to_err)
        })
    }

    /// Visible files (present or unreadable, online roots) whose content is
    /// exactly `hash`, within `roots` (empty = all), by path.
    pub fn files_with_hash(
        &self,
        hash: &[u8; 32],
        roots: &[RootId],
    ) -> TrantorResult<Vec<FileRecord>> {
        let (where_sql, mut values) = where_clause(&ListFilter::default());
        let mut sql = format!(
            "SELECT {FILE_COLUMNS} FROM files f JOIN roots r ON r.id = f.root_id \
             WHERE {where_sql} AND f.content_hash = ?"
        );
        values.push(Value::Blob(hash.to_vec()));
        if !roots.is_empty() {
            sql.push_str(&format!(
                " AND f.root_id IN ({})",
                vec!["?"; roots.len()].join(", ")
            ));
            values.extend(roots.iter().map(|r| Value::Integer(r.0)));
        }
        sql.push_str(" ORDER BY f.path_key, f.id");
        self.read(|conn| {
            let mut stmt = conn.prepare(&sql).map_err(to_err)?;
            let mut rows = stmt
                .query(rusqlite::params_from_iter(values.iter()))
                .map_err(to_err)?;
            let mut out = Vec::new();
            while let Some(row) = rows.next().map_err(to_err)? {
                out.push(row_to_file(row)?);
            }
            Ok(out)
        })
    }

    /// How many visible files within `roots` (empty = all) have a known
    /// hash, and how many could be hashed but are not yet.
    pub fn hash_coverage(&self, roots: &[RootId]) -> TrantorResult<HashCoverage> {
        let (where_sql, mut values) = where_clause(&ListFilter::default());
        let mut sql = format!(
            "SELECT COALESCE(SUM(f.content_hash IS NOT NULL), 0), \
             COALESCE(SUM(f.content_hash IS NULL AND {HASHABLE} AND NOT EXISTS \
             (SELECT 1 FROM hash_failures h WHERE h.file_id = f.id)), 0) \
             FROM files f JOIN roots r ON r.id = f.root_id WHERE {where_sql}"
        );
        if !roots.is_empty() {
            sql.push_str(&format!(
                " AND f.root_id IN ({})",
                vec!["?"; roots.len()].join(", ")
            ));
            values.extend(roots.iter().map(|r| Value::Integer(r.0)));
        }
        self.read(|conn| {
            let (hashed, unhashed): (i64, i64) = conn
                .prepare(&sql)
                .map_err(to_err)?
                .query_row(rusqlite::params_from_iter(values.iter()), |r| {
                    Ok((r.get(0)?, r.get(1)?))
                })
                .map_err(to_err)?;
            Ok(HashCoverage {
                hashed: col_u64(hashed),
                unhashed: col_u64(unhashed),
            })
        })
    }

    /// Record that `file` was sent to the Recycle Bin by Trantor: it is
    /// marked missing (as a scan would) so it leaves every listing at once.
    /// Returns `false` if the row was not present any more.
    pub fn mark_file_removed(&self, file: FileId) -> TrantorResult<bool> {
        let now = self.now_ms();
        self.write(|tx| {
            let n = tx
                .prepare_cached(
                    "UPDATE files SET state = 'missing', updated_at = ?2 \
                     WHERE id = ?1 AND state IN ('present', 'unreadable')",
                )
                .map_err(to_err)?
                .execute(params![file.0, now])
                .map_err(to_err)?;
            Ok(n > 0)
        })
    }

    /// Every duplicate set visible under `root` (or all roots), split by
    /// extension so callers can bucket them by file type.
    pub fn duplicate_rows(&self, root: Option<RootId>) -> TrantorResult<Vec<DuplicateRow>> {
        let filter = ListFilter {
            root,
            ..ListFilter::default()
        };
        let (where_sql, params) = where_clause(&filter);
        let mut all = params.clone();
        all.extend(params);
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached(&format!(
                    "WITH d AS (SELECT f.content_hash AS h FROM files f \
                       JOIN roots r ON r.id = f.root_id \
                       WHERE {where_sql} AND f.content_hash IS NOT NULL \
                       GROUP BY f.content_hash HAVING COUNT(*) > 1) \
                     SELECT f.content_hash, {TYPE_KEY_SQL} AS t, COUNT(*), MAX(f.size) FROM files f \
                       JOIN roots r ON r.id = f.root_id JOIN d ON d.h = f.content_hash \
                     WHERE {where_sql} GROUP BY f.content_hash, t"
                ))
                .map_err(to_err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(all.iter()), |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                })
                .map_err(to_err)?;
            let mut out = Vec::new();
            for row in rows {
                let (h, ext, n, size) = row.map_err(to_err)?;
                let Ok(hash) = <[u8; 32]>::try_from(h.as_slice()) else {
                    continue;
                };
                out.push(DuplicateRow {
                    hash,
                    ext,
                    files: col_u64(n),
                    size: col_u64(size),
                });
            }
            Ok(out)
        })
    }

    /// One page of files that have a byte-identical copy among the files
    /// matching `filter` (sets are formed within the filter: the Images
    /// list shows images that have an image copy). Most copies first,
    /// the copies of each set together, by path within a set.
    pub fn list_duplicates(
        &self,
        filter: &ListFilter,
        offset: u32,
        limit: u32,
    ) -> TrantorResult<DuplicatePage> {
        let (where_sql, params) = where_clause(filter);
        let dup_cte = format!(
            "WITH d AS (SELECT f.content_hash AS h, COUNT(*) AS n, MAX(f.size) AS size \
               FROM files f JOIN roots r ON r.id = f.root_id \
               WHERE {where_sql} AND f.content_hash IS NOT NULL \
               GROUP BY f.content_hash HAVING COUNT(*) > 1)"
        );
        self.read(|conn| {
            let mut page_params = params.clone();
            page_params.extend(params.iter().cloned());
            page_params.push(Value::Integer(i64::from(limit)));
            page_params.push(Value::Integer(i64::from(offset)));
            let mut stmt = conn
                .prepare_cached(&format!(
                    "{dup_cte} SELECT {FILE_COLUMNS} FROM files f \
                       JOIN roots r ON r.id = f.root_id JOIN d ON d.h = f.content_hash \
                     WHERE {where_sql} \
                     ORDER BY d.n DESC, d.size DESC, d.h, f.path_key, f.id LIMIT ? OFFSET ?"
                ))
                .map_err(to_err)?;
            let mut rows = stmt
                .query(rusqlite::params_from_iter(page_params.iter()))
                .map_err(to_err)?;
            let mut files = Vec::new();
            while let Some(row) = rows.next().map_err(to_err)? {
                files.push(row_to_file(row)?);
            }
            let (sets, total, extra): (i64, i64, i64) = conn
                .prepare_cached(&format!(
                    "{dup_cte} SELECT COUNT(*), COALESCE(SUM(n), 0), \
                     COALESCE(SUM((n - 1) * size), 0) FROM d"
                ))
                .map_err(to_err)?
                .query_row(rusqlite::params_from_iter(params.iter()), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(to_err)?;
            Ok(DuplicatePage {
                files,
                total_files: col_u64(total),
                total_sets: col_u64(sets),
                extra_bytes: col_u64(extra),
            })
        })
    }
}
