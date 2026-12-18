//! Content index repository (Phase 2): the extraction work list, storing
//! extraction runs and chunks, and per-file content facts.
//!
//! Extraction state lives on the `files` row (`extract_status`), so the work
//! list survives restarts without one queued job per file: a file is waiting
//! for extraction while it is present, eligible (no `skip_reason`), of a
//! supported type and `extract_status = 'pending'`.

use crate::clock::timestamp_to_ns;
use crate::codec::{to_json, u64_col};
use crate::files::{FILE_COLUMNS, row_to_file};
use crate::store::Store;
use crate::to_err;
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use trantor_domain::{ChunkRecord, FileId, FileRecord, TrantorResult};

/// Structural facts about a document, stored with its extraction run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub slides: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sheets: Vec<String>,
    #[serde(default)]
    pub words: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// A finished extraction to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewExtraction {
    pub content_hash: [u8; 32],
    pub extractor: String,
    pub extractor_version: u32,
    pub chunker_version: u32,
    pub warnings: Vec<String>,
    pub meta: ContentMeta,
    pub chunks: Vec<ChunkRecord>,
}

/// Terminal outcomes other than success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExtractOutcome {
    Unsupported,
    Encrypted,
    /// Intentionally not extracted (too large...).
    Skipped,
    Failed,
}

impl ExtractOutcome {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Encrypted => "encrypted",
            Self::Skipped => "skipped",
            Self::Failed => "failed",
        }
    }
}

/// Counts of content-eligible files by extraction status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContentCounts {
    /// Waiting for extraction (supported types only).
    pub pending: u64,
    pub extracted: u64,
    /// Unsupported, encrypted, skipped or failed.
    pub not_extracted: u64,
    pub chunks: u64,
}

/// What the stored extraction says about one file (preview pane).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentInfo {
    pub extractor: String,
    pub meta: ContentMeta,
    pub warnings: Vec<String>,
    pub chunks: u64,
}

fn ext_list(exts: &[&str]) -> (String, Vec<Value>) {
    let marks = vec!["?"; exts.len().max(1)].join(", ");
    let mut vals: Vec<Value> = exts.iter().map(|e| Value::Text((*e).to_owned())).collect();
    if vals.is_empty() {
        vals.push(Value::Null);
    }
    (marks, vals)
}

impl Store {
    /// Up to `limit` files waiting for extraction whose extension is in
    /// `extensions`, most recently modified first. Files of offline roots
    /// are left for later.
    pub fn pending_extraction(
        &self,
        extensions: &[&str],
        limit: u32,
    ) -> TrantorResult<Vec<FileRecord>> {
        let (marks, mut vals) = ext_list(extensions);
        vals.push(Value::Integer(i64::from(limit)));
        self.read(|conn| {
            let sql = format!(
                "SELECT {FILE_COLUMNS} FROM files f JOIN roots r ON r.id = f.root_id \
                 WHERE f.extract_status = 'pending' AND f.ext IN ({marks}) \
                 AND f.state = 'present' AND f.skip_reason IS NULL AND r.state <> 'offline' \
                 ORDER BY f.mtime_ns DESC, f.id LIMIT ?"
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(to_err)?;
            let mut rows = stmt
                .query(rusqlite::params_from_iter(vals))
                .map_err(to_err)?;
            let mut out = Vec::new();
            while let Some(row) = rows.next().map_err(to_err)? {
                out.push(row_to_file(row)?);
            }
            Ok(out)
        })
    }

    /// Store a successful extraction of `file` (as it was when read). Returns
    /// `false` and stores nothing if the file changed, vanished or was
    /// excluded meanwhile; the next scan re-queues it.
    pub fn save_extraction(&self, file: &FileRecord, run: &NewExtraction) -> TrantorResult<bool> {
        let now = self.now_ms();
        let size = u64_col(file.size_bytes)?;
        let mtime = file.modified_at.map(timestamp_to_ns);
        let warnings = if run.warnings.is_empty() {
            None
        } else {
            Some(to_json(&run.warnings)?)
        };
        let meta = to_json(&run.meta)?;
        self.write(|tx| {
            if !still_current(tx, file.id, size, mtime)? {
                return Ok(false);
            }
            tx.prepare_cached("DELETE FROM extraction_runs WHERE file_id = ?1")
                .map_err(to_err)?
                .execute(params![file.id.0])
                .map_err(to_err)?;
            tx.prepare_cached(
                "INSERT INTO extraction_runs (file_id, content_hash, extractor_id, \
                 extractor_version, chunker_version, warnings_json, meta_json, created_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .map_err(to_err)?
            .execute(params![
                file.id.0,
                run.content_hash.as_slice(),
                run.extractor,
                run.extractor_version,
                run.chunker_version,
                warnings,
                meta,
                now
            ])
            .map_err(to_err)?;
            let run_id = tx.last_insert_rowid();
            let mut ins = tx
                .prepare_cached(
                    "INSERT INTO chunks (extraction_run_id, ordinal, text, byte_start, byte_end, \
                     page, slide, sheet, text_hash) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                )
                .map_err(to_err)?;
            for c in &run.chunks {
                let hash: [u8; 32] = Sha256::digest(c.text.as_bytes()).into();
                ins.execute(params![
                    run_id,
                    c.ordinal,
                    c.text,
                    u64_col(c.provenance.byte_start)?,
                    u64_col(c.provenance.byte_end)?,
                    c.provenance.page,
                    c.provenance.slide,
                    c.provenance.sheet,
                    hash.as_slice()
                ])
                .map_err(to_err)?;
            }
            tx.prepare_cached(
                "UPDATE files SET extract_status = 'extracted', extract_detail = ?2, \
                 extractor_version = ?3, content_hash = ?4, stage = 'extracted', \
                 stage_error = NULL, updated_at = ?5 WHERE id = ?1",
            )
            .map_err(to_err)?
            .execute(params![
                file.id.0,
                run.extractor,
                run.extractor_version,
                run.content_hash.as_slice(),
                now
            ])
            .map_err(to_err)?;
            Ok(true)
        })
    }

    /// One OCR candidate at a time. Metadata-only image types become
    /// eligible by opt-in, never bypassing the root's own extension policy.
    pub fn next_ocr(&self, images: bool, pdfs: bool) -> TrantorResult<Option<FileRecord>> {
        self.next_ocr_after(images, pdfs, 0)
    }

    /// Seek by primary key instead of rescanning every completed file.
    pub fn next_ocr_after(
        &self,
        images: bool,
        pdfs: bool,
        after: i64,
    ) -> TrantorResult<Option<FileRecord>> {
        self.read(|conn| {
            let sql=format!("SELECT {FILE_COLUMNS} FROM files f JOIN roots r ON r.id=f.root_id
                WHERE f.id > ?3 AND f.state='present' AND r.state NOT IN ('offline','inaccessible')
                  AND f.size <= json_extract(r.policy_json,'$.max_content_bytes')
                  AND (json_array_length(r.policy_json,'$.content_extensions')=0 OR
                       f.ext IN (SELECT lower(value) FROM json_each(r.policy_json,'$.content_extensions')))
                  AND ((?1 AND f.ext IN ('png','jpg','jpeg','bmp','tif','tiff')
                    AND (f.skip_reason IS NULL OR f.skip_reason='metadata only: file type')
                    AND f.extract_status='pending')
                    OR (?2 AND f.ext='pdf' AND f.skip_reason IS NULL AND f.extract_status='extracted'
                    AND EXISTS (SELECT 1 FROM extraction_runs er WHERE er.file_id=f.id
                       AND er.extractor_id NOT IN ('windows-ocr','paddle-ocr-en')
                       AND NOT EXISTS (SELECT 1 FROM chunks c WHERE c.extraction_run_id=er.id))))
                ORDER BY f.id LIMIT 1");
            let mut stmt=conn.prepare_cached(&sql).map_err(to_err)?;
            let mut rows=stmt.query(params![images,pdfs,after]).map_err(to_err)?;
            rows.next().map_err(to_err)?.map(row_to_file).transpose()
        })
    }

    pub fn retry_ocr(&self) -> TrantorResult<()> {
        self.write(|tx| {
            tx.execute(
                "UPDATE files SET extract_status='pending',extract_detail=NULL,stage_error=NULL
                WHERE extract_status='failed' AND extract_detail LIKE 'OCR failed:%'",
                [],
            )
            .map_err(to_err)?;
            Ok(())
        })
    }

    /// Record that `file` could not be (or was deliberately not) extracted,
    /// with a short reason. Same staleness rule as [`Self::save_extraction`].
    pub fn mark_extraction(
        &self,
        file: &FileRecord,
        outcome: ExtractOutcome,
        reason: &str,
    ) -> TrantorResult<bool> {
        let now = self.now_ms();
        let size = u64_col(file.size_bytes)?;
        let mtime = file.modified_at.map(timestamp_to_ns);
        self.write(|tx| {
            if !still_current(tx, file.id, size, mtime)? {
                return Ok(false);
            }
            let failed = outcome == ExtractOutcome::Failed;
            tx.prepare_cached(
                "UPDATE files SET extract_status = ?2, extract_detail = ?3, \
                 stage = CASE WHEN ?4 THEN 'failed' ELSE 'metadata' END, \
                 stage_error = CASE WHEN ?4 THEN ?3 ELSE NULL END, updated_at = ?5 WHERE id = ?1",
            )
            .map_err(to_err)?
            .execute(params![file.id.0, outcome.as_str(), reason, failed, now])
            .map_err(to_err)?;
            Ok(true)
        })
    }

    /// Put every extracted or failed file of these types back in the queue
    /// (after an extractor upgrade). Returns how many were re-queued.
    pub fn requeue_extraction(&self, extensions: &[&str]) -> TrantorResult<u64> {
        let (marks, vals) = ext_list(extensions);
        self.write(|tx| {
            let n = tx
                .execute(
                    &format!(
                        "UPDATE files SET extract_status = 'pending', extract_detail = NULL \
                         WHERE extract_status <> 'pending' AND ext IN ({marks})"
                    ),
                    rusqlite::params_from_iter(vals),
                )
                .map_err(to_err)?;
            Ok(n as u64)
        })
    }

    /// Extraction progress over content-eligible files of these types.
    pub fn content_counts(&self, extensions: &[&str]) -> TrantorResult<ContentCounts> {
        let (marks, vals) = ext_list(extensions);
        self.read(|conn| {
            let sql = format!(
                "SELECT \
                   coalesce(sum(f.extract_status = 'pending' AND f.ext IN ({marks})), 0), \
                   coalesce(sum(f.extract_status = 'extracted'), 0), \
                   coalesce(sum(f.extract_status NOT IN ('pending', 'extracted')), 0) \
                 FROM files f JOIN roots r ON r.id = f.root_id \
                 WHERE f.state = 'present' AND f.skip_reason IS NULL AND r.state <> 'offline'"
            );
            let (pending, extracted, not_extracted): (i64, i64, i64) = conn
                .prepare_cached(&sql)
                .map_err(to_err)?
                .query_row(rusqlite::params_from_iter(vals), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(to_err)?;
            let chunks: i64 = conn
                .query_row("SELECT count(*) FROM chunks", [], |r| r.get(0))
                .map_err(to_err)?;
            Ok(ContentCounts {
                pending: pending.max(0) as u64,
                extracted: extracted.max(0) as u64,
                not_extracted: not_extracted.max(0) as u64,
                chunks: chunks.max(0) as u64,
            })
        })
    }

    /// Stored extraction facts for one file, if it has been extracted.
    pub fn content_info(&self, file: FileId) -> TrantorResult<Option<ContentInfo>> {
        self.read(|conn| {
            let row: Option<(String, Option<String>, Option<String>, i64)> = conn
                .prepare_cached(
                    "SELECT er.extractor_id, er.meta_json, er.warnings_json, \
                     (SELECT count(*) FROM chunks c WHERE c.extraction_run_id = er.id) \
                     FROM extraction_runs er WHERE er.file_id = ?1 ORDER BY er.id DESC LIMIT 1",
                )
                .map_err(to_err)?
                .query_row(params![file.0], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                })
                .optional()
                .map_err(to_err)?;
            Ok(row.map(|(extractor, meta, warnings, chunks)| ContentInfo {
                extractor,
                meta: meta
                    .and_then(|m| serde_json::from_str(&m).ok())
                    .unwrap_or_default(),
                warnings: warnings
                    .and_then(|w| serde_json::from_str(&w).ok())
                    .unwrap_or_default(),
                chunks: chunks.max(0) as u64,
            }))
        })
    }

    /// Chunks of a file's current extraction, in order (for embedding and
    /// the evidence packet). Returns `(chunk id, text hash, record)`.
    pub fn file_chunks(&self, file: FileId) -> TrantorResult<Vec<(ChunkRecord, [u8; 32])>> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT c.id, c.ordinal, c.text, c.byte_start, c.byte_end, c.page, c.slide, \
                     c.sheet, c.text_hash, er.chunker_version FROM chunks c \
                     JOIN extraction_runs er ON er.id = c.extraction_run_id \
                     WHERE er.file_id = ?1 ORDER BY c.ordinal",
                )
                .map_err(to_err)?;
            let mut rows = stmt.query(params![file.0]).map_err(to_err)?;
            let mut out = Vec::new();
            while let Some(r) = rows.next().map_err(to_err)? {
                out.push(chunk_row(r, file)?);
            }
            Ok(out)
        })
    }
}

pub(crate) fn chunk_row(
    r: &rusqlite::Row<'_>,
    file: FileId,
) -> TrantorResult<(ChunkRecord, [u8; 32])> {
    let hash: Vec<u8> = r.get(8).map_err(to_err)?;
    let start: i64 = r.get(3).map_err(to_err)?;
    let end: i64 = r.get(4).map_err(to_err)?;
    Ok((
        ChunkRecord {
            id: trantor_domain::ChunkId(r.get(0).map_err(to_err)?),
            file_id: file,
            extraction_version: r.get(9).map_err(to_err)?,
            ordinal: r.get(1).map_err(to_err)?,
            text: r.get(2).map_err(to_err)?,
            provenance: trantor_domain::Provenance {
                byte_start: start.max(0) as u64,
                byte_end: end.max(0) as u64,
                page: r.get(5).map_err(to_err)?,
                slide: r.get(6).map_err(to_err)?,
                sheet: r.get(7).map_err(to_err)?,
            },
        },
        <[u8; 32]>::try_from(hash.as_slice()).unwrap_or([0; 32]),
    ))
}

/// The file row still describes the bytes that were read, and is eligible.
pub(crate) fn still_current(
    tx: &rusqlite::Transaction<'_>,
    id: FileId,
    size: i64,
    mtime: Option<i64>,
) -> TrantorResult<bool> {
    let ok: Option<bool> = tx
        .prepare_cached(
            "SELECT size = ?2 AND mtime_ns IS ?3 AND state = 'present' \
             FROM files WHERE id = ?1",
        )
        .map_err(to_err)?
        .query_row(params![id.0, size, mtime], |r| r.get(0))
        .optional()
        .map_err(to_err)?;
    Ok(ok.unwrap_or(false))
}
