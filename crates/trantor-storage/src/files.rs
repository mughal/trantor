//! [`FileRepository`] implementation and the scan [`DiscoverySink`].

use crate::clock::{ms_to_timestamp, ns_to_timestamp, timestamp_to_ns};
use crate::codec::{col_u64, enum_str, hex, parse_enum, u64_col};
use crate::paths::{StoredPath, file_name, normalize_key, path_key, restore};
use crate::roots::root_not_found;
use crate::store::Store;
use crate::to_err;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::path::Path;
use std::sync::Mutex;
use trantor_domain::ports::{
    Coverage, DiscoverySink, FileRepository, PathChange, ScanSession, UpsertOutcome,
};
use trantor_domain::{
    DiscoveredFile, ErrorKind, ExtractorStatus, FileId, FileIdentity, FileRecord, FileState,
    HashState, IndexStage, RootId, TrantorError, TrantorResult,
};

/// Columns selected for a [`FileRecord`], from `files f JOIN roots r`.
pub(crate) const FILE_COLUMNS: &str = "f.id, f.root_id, f.display_path, f.path_raw, f.rel_path, \
     f.volume_serial, f.file_ref, f.size, f.mtime_ns, f.ctime_ns, f.ext, f.mime, f.state, \
     r.state, f.stage, f.extract_status, f.extract_detail, f.extractor_version, f.content_hash, \
     f.last_seen_generation, f.skip_reason, f.kind";

/// Number of columns in [`FILE_COLUMNS`].
pub(crate) const FILE_COLUMN_COUNT: usize = 22;

pub(crate) fn row_to_file(row: &rusqlite::Row<'_>) -> TrantorResult<FileRecord> {
    let e = to_err;
    let display: String = row.get(2).map_err(e)?;
    let raw: Option<Vec<u8>> = row.get(3).map_err(e)?;
    let volume: Option<i64> = row.get(5).map_err(e)?;
    let file_ref: Option<Vec<u8>> = row.get(6).map_err(e)?;
    let mtime: Option<i64> = row.get(8).map_err(e)?;
    let ctime: Option<i64> = row.get(9).map_err(e)?;
    let state: String = row.get(12).map_err(e)?;
    let root_state: String = row.get(13).map_err(e)?;
    let stage: String = row.get(14).map_err(e)?;
    let extract_status: String = row.get(15).map_err(e)?;
    let extract_detail: Option<String> = row.get(16).map_err(e)?;
    let extractor_version: Option<i64> = row.get(17).map_err(e)?;
    let hash: Option<Vec<u8>> = row.get(18).map_err(e)?;
    let skip_reason: Option<String> = row.get(20).map_err(e)?;

    let identity = match (
        volume,
        file_ref
            .as_deref()
            .and_then(|b| <[u8; 16]>::try_from(b).ok()),
    ) {
        (Some(v), Some(r)) => Some(FileIdentity {
            volume_id: v as u64,
            file_index: u128::from_le_bytes(r),
        }),
        _ => None,
    };
    let state = if root_state == "offline" {
        FileState::Offline
    } else {
        parse_enum("files.state", &state)?
    };
    let detail = || extract_detail.clone().unwrap_or_default();
    let extractor = match extract_status.as_str() {
        // Unreadable, excluded or metadata-only files never reach extraction;
        // report why instead of "pending".
        "pending" => skip_reason.map_or(ExtractorStatus::Pending, ExtractorStatus::Skipped),
        "extracted" => ExtractorStatus::Extracted {
            extractor: detail(),
            version: extractor_version
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0),
        },
        "skipped" => ExtractorStatus::Skipped(detail()),
        "unsupported" => ExtractorStatus::Unsupported,
        "encrypted" => ExtractorStatus::Encrypted,
        "failed" => ExtractorStatus::Failed(detail()),
        other => {
            return Err(TrantorError::storage(format!(
                "unexpected value {other:?} in column files.extract_status"
            )));
        }
    };
    Ok(FileRecord {
        id: FileId(row.get(0).map_err(e)?),
        root_id: RootId(row.get(1).map_err(e)?),
        path: restore(&display, raw.as_deref()),
        display_path: row.get(4).map_err(e)?,
        identity,
        size_bytes: col_u64(row.get(7).map_err(e)?),
        modified_at: mtime.and_then(ns_to_timestamp),
        created_at: ctime.and_then(ns_to_timestamp),
        extension: row.get(10).map_err(e)?,
        mime: row.get(11).map_err(e)?,
        state,
        stage: parse_enum::<IndexStage>("files.stage", &stage)?,
        extractor,
        content_hash: hash.map_or(HashState::NotHashed, |h| HashState::Hashed(hex(&h))),
        last_seen_generation: col_u64(row.get(19).map_err(e)?),
        detected_type: row.get(21).map_err(e)?,
    })
}

fn file_not_found(id: FileId) -> TrantorError {
    TrantorError::new(ErrorKind::NotFound, format!("file {id} not found"))
}

fn load_file(
    conn: &Connection,
    where_clause: &str,
    param: &dyn rusqlite::ToSql,
) -> TrantorResult<Option<FileRecord>> {
    let mut stmt = conn
        .prepare_cached(&format!(
            "SELECT {FILE_COLUMNS} FROM files f JOIN roots r ON r.id = f.root_id WHERE {where_clause}"
        ))
        .map_err(to_err)?;
    let mut rows = stmt.query([param]).map_err(to_err)?;
    rows.next().map_err(to_err)?.map(row_to_file).transpose()
}

/// Column values derived from one discovered file.
struct Prepared<'a> {
    file: &'a DiscoveredFile,
    path: StoredPath,
    rel_key: String,
    name: &'a str,
    name_key: String,
    volume: Option<i64>,
    file_ref: Option<[u8; 16]>,
    size: i64,
    mtime: Option<i64>,
    ctime: Option<i64>,
    state: String,
}

impl<'a> Prepared<'a> {
    fn new(file: &'a DiscoveredFile) -> TrantorResult<Self> {
        if !matches!(
            file.state,
            FileState::Present | FileState::Unreadable | FileState::Excluded
        ) {
            return Err(TrantorError::new(
                ErrorKind::InvalidInput,
                format!("a scan cannot report state {:?}", file.state),
            ));
        }
        let rel = file.rel_path.trim_matches('/');
        if rel.is_empty() || rel.contains('\\') {
            return Err(TrantorError::new(
                ErrorKind::InvalidInput,
                format!("invalid relative path {:?}", file.rel_path),
            ));
        }
        let name = file_name(&file.rel_path);
        Ok(Self {
            file,
            path: StoredPath::new(&file.path),
            rel_key: normalize_key(&file.rel_path, true),
            name,
            name_key: normalize_key(name, true),
            volume: file.identity.map(|i| i.volume_id as i64),
            file_ref: file.identity.map(|i| i.file_index.to_le_bytes()),
            size: u64_col(file.size_bytes)?,
            mtime: file.modified_at.map(timestamp_to_ns),
            ctime: file.created_at.map(timestamp_to_ns),
            state: enum_str(&file.state)?,
        })
    }
}

/// The stored row an incoming file is compared against.
struct Existing {
    id: i64,
    root_id: i64,
    display_path: String,
    rel_path: String,
    volume: Option<i64>,
    file_ref: Option<Vec<u8>>,
    size: i64,
    mtime: Option<i64>,
}

impl Existing {
    fn from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: r.get(0)?,
            root_id: r.get(1)?,
            display_path: r.get(2)?,
            rel_path: r.get(3)?,
            volume: r.get(4)?,
            file_ref: r.get(5)?,
            size: r.get(6)?,
            mtime: r.get(7)?,
        })
    }

    /// True if content-derived data may be stale.
    fn content_changed(&self, p: &Prepared<'_>) -> bool {
        self.size != p.size
            || self.mtime != p.mtime
            || (p.file_ref.is_some()
                && (self.volume != p.volume
                    || self.file_ref.as_deref() != p.file_ref.as_ref().map(<[u8; 16]>::as_slice)))
    }
}

const EXISTING_COLUMNS: &str =
    "id, root_id, display_path, rel_path, volume_serial, file_ref, size, mtime_ns";

fn upsert_one(
    tx: &Transaction<'_>,
    root: RootId,
    generation: i64,
    now: i64,
    p: &Prepared<'_>,
    out: &mut UpsertOutcome,
) -> TrantorResult<()> {
    let by_path = tx
        .prepare_cached(&format!(
            "SELECT {EXISTING_COLUMNS} FROM files WHERE path_key = ?1"
        ))
        .map_err(to_err)?
        .query_row([&p.path.key], Existing::from_row)
        .optional()
        .map_err(to_err)?;

    // A path we have not seen: is it a known file (same volume + file id)
    // that moved? Only rows not yet seen in this generation qualify, so a
    // second hard link to an already visited file gets its own row.
    let (existing, moved) = match by_path {
        Some(e) => (Some(e), false),
        None => match (p.volume, p.file_ref) {
            (Some(volume), Some(file_ref)) => {
                let e = tx
                    .prepare_cached(&format!(
                        "SELECT {EXISTING_COLUMNS} FROM files \
                         WHERE root_id = ?1 AND volume_serial = ?2 AND file_ref = ?3 \
                         AND last_seen_generation < ?4 ORDER BY id LIMIT 1"
                    ))
                    .map_err(to_err)?
                    .query_row(
                        params![root.0, volume, file_ref.as_slice(), generation],
                        Existing::from_row,
                    )
                    .optional()
                    .map_err(to_err)?;
                let moved = e.is_some();
                (e, moved)
            }
            _ => (None, false),
        },
    };

    let Some(existing) = existing else {
        tx.prepare_cached(
            "INSERT INTO files (root_id, rel_path, rel_key, name, name_key, display_path, \
             path_key, path_raw, volume_serial, file_ref, size, mtime_ns, ctime_ns, ext, mime, \
             state, skip_reason, last_seen_generation, first_seen_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, \
             ?18, ?19, ?19)",
        )
        .map_err(to_err)?
        .execute(params![
            root.0,
            p.file.rel_path,
            p.rel_key,
            p.name,
            p.name_key,
            p.path.display,
            p.path.key,
            p.path.raw,
            p.volume,
            p.file_ref.as_ref().map(<[u8; 16]>::as_slice),
            p.size,
            p.mtime,
            p.ctime,
            p.file.extension,
            p.file.mime,
            p.state,
            p.file.skip_reason,
            generation,
            now,
        ])
        .map_err(to_err)?;
        let id = tx.last_insert_rowid();
        add_location(tx, id, &p.path, now)?;
        out.inserted.push(FileId(id));
        return Ok(());
    };

    if existing.root_id != root.0 {
        return Err(TrantorError::new(
            ErrorKind::InvalidInput,
            format!("{} is already indexed under another root", p.path.display),
        ));
    }

    let id = existing.id;
    // Moved, or same key but different spelling (case-only rename on Windows).
    let path_changed =
        moved || existing.display_path != p.path.display || existing.rel_path != p.file.rel_path;
    if path_changed {
        tx.prepare_cached(
            "UPDATE files SET rel_path = ?2, rel_key = ?3, name = ?4, name_key = ?5, \
             display_path = ?6, path_key = ?7, path_raw = ?8 WHERE id = ?1",
        )
        .map_err(to_err)?
        .execute(params![
            id,
            p.file.rel_path,
            p.rel_key,
            p.name,
            p.name_key,
            p.path.display,
            p.path.key,
            p.path.raw
        ])
        .map_err(to_err)?;
        tx.prepare_cached(
            "UPDATE file_locations SET to_at = ?2 WHERE file_id = ?1 AND to_at IS NULL",
        )
        .map_err(to_err)?
        .execute(params![id, now])
        .map_err(to_err)?;
        add_location(tx, id, &p.path, now)?;
        out.renamed.push(FileId(id));
    }

    let changed = existing.content_changed(p);
    if changed {
        // Metadata changed: content-derived state is stale.
        tx.prepare_cached(
            "UPDATE files SET volume_serial = ?2, file_ref = ?3, size = ?4, mtime_ns = ?5, \
             ctime_ns = ?6, ext = ?7, mime = ?8, state = ?9, skip_reason = ?10, \
             last_seen_generation = ?11, updated_at = ?12, stage = 'discovered', \
             stage_error = NULL, extract_status = 'pending', extract_detail = NULL, \
             extractor_version = NULL, content_hash = NULL WHERE id = ?1",
        )
        .map_err(to_err)?
        .execute(params![
            id,
            p.volume,
            p.file_ref.as_ref().map(<[u8; 16]>::as_slice),
            p.size,
            p.mtime,
            p.ctime,
            p.file.extension,
            p.file.mime,
            p.state,
            p.file.skip_reason,
            generation,
            now
        ])
        .map_err(to_err)?;
        out.changed.push(FileId(id));
    } else {
        let n = tx
            .prepare_cached(
                "UPDATE files SET last_seen_generation = ?2, state = ?3, skip_reason = ?4, \
                 ext = ?5, mime = coalesce(?6, mime), updated_at = ?7 \
                 WHERE id = ?1 AND (state IS NOT ?3 OR skip_reason IS NOT ?4 OR ext IS NOT ?5 \
                 OR (?6 IS NOT NULL AND mime IS NOT ?6) OR ?8)",
            )
            .map_err(to_err)?
            .execute(params![
                id,
                generation,
                p.state,
                p.file.skip_reason,
                p.file.extension,
                p.file.mime,
                now,
                path_changed
            ])
            .map_err(to_err)?;
        if n == 0 {
            // Nothing but the generation moved; keep updated_at meaningful.
            tx.prepare_cached("UPDATE files SET last_seen_generation = ?2 WHERE id = ?1")
                .map_err(to_err)?
                .execute(params![id, generation])
                .map_err(to_err)?;
        }
        if !path_changed {
            out.unchanged += 1;
        }
    }
    Ok(())
}

fn add_location(
    tx: &Transaction<'_>,
    file_id: i64,
    path: &StoredPath,
    now: i64,
) -> TrantorResult<()> {
    tx.prepare_cached(
        "INSERT INTO file_locations (file_id, path_key, display_path, from_at) VALUES (?1, ?2, ?3, ?4)",
    )
    .map_err(to_err)?
    .execute(params![file_id, path.key, path.display, now])
    .map_err(to_err)?;
    Ok(())
}

impl FileRepository for Store {
    fn upsert_discovered(
        &self,
        root: RootId,
        generation: u64,
        batch: &[DiscoveredFile],
    ) -> TrantorResult<UpsertOutcome> {
        let prepared = batch
            .iter()
            .map(Prepared::new)
            .collect::<TrantorResult<Vec<_>>>()?;
        let generation = u64_col(generation)?;
        let now = self.now_ms();
        self.write(|tx| {
            let open: Option<(String, i64, i64)> = tx
                .query_row(
                    "SELECT state, scan_generation, last_complete_generation FROM roots WHERE id = ?1",
                    [root.0],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(to_err)?;
            let Some((state, current, completed)) = open else {
                return Err(root_not_found(root));
            };
            if state == "offline" {
                return Err(TrantorError::new(ErrorKind::Offline, format!("root {root} is offline")));
            }
            if generation != current || completed >= current {
                return Err(TrantorError::new(
                    ErrorKind::InvalidInput,
                    format!("scan generation {generation} of root {root} is not open"),
                ));
            }
            let mut out = UpsertOutcome::default();
            for p in &prepared {
                upsert_one(tx, root, generation, now, p, &mut out)?;
            }
            Ok(out)
        })
    }

    fn file(&self, id: FileId) -> TrantorResult<FileRecord> {
        self.read(|conn| load_file(conn, "f.id = ?1", &id.0))?
            .ok_or_else(|| file_not_found(id))
    }

    fn file_by_path(&self, path: &Path) -> TrantorResult<Option<FileRecord>> {
        let key = path_key(path);
        self.read(|conn| load_file(conn, "f.path_key = ?1", &key))
    }

    fn path_history(&self, id: FileId) -> TrantorResult<Vec<PathChange>> {
        self.read(|conn| {
            let exists: bool = conn
                .query_row(
                    "SELECT EXISTS (SELECT 1 FROM files WHERE id = ?1)",
                    [id.0],
                    |r| r.get(0),
                )
                .map_err(to_err)?;
            if !exists {
                return Err(file_not_found(id));
            }
            let mut stmt = conn
                .prepare_cached(
                    "SELECT display_path, from_at, to_at FROM file_locations \
                     WHERE file_id = ?1 ORDER BY from_at, id",
                )
                .map_err(to_err)?;
            let rows = stmt
                .query_map([id.0], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, Option<i64>>(2)?,
                    ))
                })
                .map_err(to_err)?;
            let mut out = Vec::new();
            for row in rows {
                let (path, from, to) = row.map_err(to_err)?;
                let from = ms_to_timestamp(from)
                    .ok_or_else(|| TrantorError::storage("file_locations.from_at out of range"))?;
                out.push(PathChange {
                    path: path.into(),
                    from,
                    to: to.and_then(ms_to_timestamp),
                });
            }
            Ok(out)
        })
    }

    fn coverage(&self, root: Option<RootId>) -> TrantorResult<Coverage> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT CASE WHEN r.state = 'offline' THEN 'offline' ELSE f.state END, COUNT(*) \
                     FROM files f JOIN roots r ON r.id = f.root_id \
                     WHERE ?1 IS NULL OR f.root_id = ?1 GROUP BY 1",
                )
                .map_err(to_err)?;
            let rows = stmt
                .query_map([root.map(|r| r.0)], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(to_err)?;
            let mut c = Coverage::default();
            for row in rows {
                let (state, n) = row.map_err(to_err)?;
                let n = col_u64(n);
                match state.as_str() {
                    "present" => c.present = n,
                    "missing" => c.missing = n,
                    "offline" => c.offline = n,
                    "excluded" => c.excluded = n,
                    "unreadable" => c.unreadable = n,
                    other => {
                        return Err(TrantorError::storage(format!(
                            "unexpected value {other:?} in column files.state"
                        )));
                    }
                }
            }
            Ok(c)
        })
    }
}

/// Running totals of a scan, for progress reporting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ScanTotals {
    pub inserted: u64,
    pub changed: u64,
    pub renamed: u64,
    pub unchanged: u64,
}

/// [`DiscoverySink`] bound to one scan generation: each batch is persisted
/// in one transaction before `accept_batch` returns.
#[derive(Debug)]
pub struct ScanSink<'a> {
    store: &'a Store,
    root: RootId,
    generation: u64,
    totals: Mutex<ScanTotals>,
}

impl Store {
    /// A sink that persists discovered files into `session`'s generation.
    #[must_use]
    pub fn scan_sink(&self, session: &ScanSession) -> ScanSink<'_> {
        ScanSink {
            store: self,
            root: session.root_id,
            generation: session.generation,
            totals: Mutex::new(ScanTotals::default()),
        }
    }
}

impl ScanSink<'_> {
    #[must_use]
    pub fn totals(&self) -> ScanTotals {
        self.totals.lock().map(|t| *t).unwrap_or_default()
    }
}

impl DiscoverySink for ScanSink<'_> {
    fn accept_batch(&self, batch: Vec<DiscoveredFile>) -> TrantorResult<()> {
        let out = self
            .store
            .upsert_discovered(self.root, self.generation, &batch)?;
        if let Ok(mut t) = self.totals.lock() {
            t.inserted += out.inserted.len() as u64;
            t.changed += out.changed.len() as u64;
            t.renamed += out.renamed.len() as u64;
            t.unchanged += out.unchanged;
        }
        Ok(())
    }
}
