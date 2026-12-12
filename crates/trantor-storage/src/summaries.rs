//! AI summaries (Phase 7, optional): the work list, storing results and
//! searching them.
//!
//! A file needs a summary while it is present and eligible, is a document
//! whose text was extracted or a picture under the size limit, and has no
//! summary row describing its current size and modification time. New and
//! changed files therefore join the work list by themselves.

use crate::clock::timestamp_to_ns;
use crate::codec::u64_col;
use crate::content::still_current;
use crate::files::{FILE_COLUMN_COUNT, FILE_COLUMNS, row_to_file};
use crate::paths::normalize_key;
use crate::store::Store;
use crate::to_err;
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, params};
use trantor_domain::{
    ChunkId, FileId, FileRecord, MatchKind, Provenance, SearchHit, SearchRequest, TrantorResult,
};

/// Which files get summaries.
#[derive(Debug, Clone, Copy)]
pub struct SummaryScope<'a> {
    /// Document extensions (summarised from their extracted text).
    pub documents: &'a [&'a str],
    /// Picture extensions (sent as a small picture). Empty to skip pictures.
    pub images: &'a [&'a str],
    pub max_image_bytes: u64,
}

impl SummaryScope<'_> {
    fn sql(&self) -> (String, Vec<Value>) {
        let marks = |n: usize| vec!["?"; n.max(1)].join(", ");
        let vals = |e: &[&str]| -> Vec<Value> {
            if e.is_empty() {
                vec![Value::Null]
            } else {
                e.iter().map(|x| Value::Text((*x).to_owned())).collect()
            }
        };
        let sql = format!(
            "f.state = 'present' AND f.skip_reason IS NULL AND r.state <> 'offline' AND \
             ((f.ext IN ({}) AND f.extract_status = 'extracted') OR \
              (f.ext IN ({}) AND f.size <= ?))",
            marks(self.documents.len()),
            marks(self.images.len())
        );
        let mut p = vals(self.documents);
        p.extend(vals(self.images));
        p.push(Value::Integer(
            i64::try_from(self.max_image_bytes).unwrap_or(i64::MAX),
        ));
        (sql, p)
    }
}

/// The current summary row matches the file's size and mtime.
const UP_TO_DATE: &str = "EXISTS (SELECT 1 FROM summaries s WHERE s.file_id = f.id \
     AND s.size = f.size AND s.mtime_ns IS f.mtime_ns)";

/// Progress over the files in scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SummaryCounts {
    pub done: u64,
    /// Could not be summarised (reason stored); retried on request.
    pub failed: u64,
    pub pending: u64,
}

/// What to store for a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummaryOutcome {
    Done(String),
    Failed(String),
}

/// A stored summary (preview pane).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSummary {
    /// The summary, or `None` when it failed.
    pub text: Option<String>,
    /// Why it failed.
    pub detail: Option<String>,
    pub model: String,
    pub host: String,
    pub created_at_ms: i64,
    /// Describes the file as it is now (false: the file changed since).
    pub current: bool,
}

/// A chunk matched for a question (AI search retrieval).
#[derive(Debug, Clone, PartialEq)]
pub struct ChunkMatch {
    pub file: FileRecord,
    pub file_name: String,
    pub chunk_id: ChunkId,
    pub text: String,
    pub provenance: Provenance,
}

/// FTS5 query matching any of the words (quoted, so operators are text).
fn any_words(words: &[String]) -> Option<String> {
    let q: Vec<String> = words
        .iter()
        .filter(|w| !w.is_empty())
        .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
        .collect();
    (!q.is_empty()).then(|| q.join(" OR "))
}

/// Words of a query, folded like the index.
fn words_of(query: &str) -> Vec<String> {
    normalize_key(query.trim(), true)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

impl Store {
    /// Up to `limit` files waiting for a summary, most recently modified
    /// first.
    pub fn pending_summaries(
        &self,
        scope: &SummaryScope<'_>,
        limit: u32,
    ) -> TrantorResult<Vec<FileRecord>> {
        let (cond, mut vals) = scope.sql();
        vals.push(Value::Integer(i64::from(limit)));
        self.read(|conn| {
            let sql = format!(
                "SELECT {FILE_COLUMNS} FROM files f JOIN roots r ON r.id = f.root_id \
                 WHERE {cond} AND NOT {UP_TO_DATE} ORDER BY f.mtime_ns DESC, f.id LIMIT ?"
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

    pub fn summary_counts(&self, scope: &SummaryScope<'_>) -> TrantorResult<SummaryCounts> {
        let (cond, vals) = scope.sql();
        self.read(|conn| {
            let sql = format!(
                "SELECT coalesce(sum(s.status = 'done'), 0), coalesce(sum(s.status = 'failed'), 0), \
                 coalesce(sum(s.file_id IS NULL), 0) \
                 FROM files f JOIN roots r ON r.id = f.root_id \
                 LEFT JOIN summaries s ON s.file_id = f.id AND s.size = f.size \
                   AND s.mtime_ns IS f.mtime_ns \
                 WHERE {cond}"
            );
            let (done, failed, pending): (i64, i64, i64) = conn
                .prepare_cached(&sql)
                .map_err(to_err)?
                .query_row(rusqlite::params_from_iter(vals), |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .map_err(to_err)?;
            Ok(SummaryCounts {
                done: done.max(0) as u64,
                failed: failed.max(0) as u64,
                pending: pending.max(0) as u64,
            })
        })
    }

    /// Store a summary (or failure) of `file` as it was when read. Returns
    /// `false` and stores nothing if the file changed or vanished meanwhile.
    pub fn save_summary(
        &self,
        file: &FileRecord,
        outcome: &SummaryOutcome,
        model: &str,
        host: &str,
    ) -> TrantorResult<bool> {
        let now = self.now_ms();
        let size = u64_col(file.size_bytes)?;
        let mtime = file.modified_at.map(timestamp_to_ns);
        let (status, summary, detail) = match outcome {
            SummaryOutcome::Done(s) => ("done", Some(s.as_str()), None),
            SummaryOutcome::Failed(d) => ("failed", None, Some(d.as_str())),
        };
        self.write(|tx| {
            if !still_current(tx, file.id, size, mtime)? {
                return Ok(false);
            }
            // Delete then insert so the FTS triggers see both rows.
            tx.prepare_cached("DELETE FROM summaries WHERE file_id = ?1")
                .map_err(to_err)?
                .execute(params![file.id.0])
                .map_err(to_err)?;
            tx.prepare_cached(
                "INSERT INTO summaries (file_id, size, mtime_ns, status, summary, detail, model, \
                 host, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )
            .map_err(to_err)?
            .execute(params![
                file.id.0, size, mtime, status, summary, detail, model, host, now
            ])
            .map_err(to_err)?;
            Ok(true)
        })
    }

    /// Forget failed summaries so they are tried again. Returns how many.
    pub fn retry_failed_summaries(&self) -> TrantorResult<u64> {
        self.write(|tx| {
            let n = tx
                .execute("DELETE FROM summaries WHERE status = 'failed'", [])
                .map_err(to_err)?;
            Ok(n as u64)
        })
    }

    /// Delete every summary (the user removed the AI settings and asked to
    /// forget what it wrote).
    pub fn delete_all_summaries(&self) -> TrantorResult<u64> {
        self.write(|tx| {
            let n = tx.execute("DELETE FROM summaries", []).map_err(to_err)?;
            Ok(n as u64)
        })
    }

    /// The stored summary of one file.
    pub fn summary(&self, file: FileId) -> TrantorResult<Option<StoredSummary>> {
        self.read(|conn| {
            conn.prepare_cached(
                "SELECT s.summary, s.detail, s.model, s.host, s.created_at, \
                 s.size = f.size AND s.mtime_ns IS f.mtime_ns \
                 FROM summaries s JOIN files f ON f.id = s.file_id WHERE s.file_id = ?1",
            )
            .map_err(to_err)?
            .query_row(params![file.0], |r| {
                Ok(StoredSummary {
                    text: r.get(0)?,
                    detail: r.get(1)?,
                    model: r.get(2)?,
                    host: r.get(3)?,
                    created_at_ms: r.get(4)?,
                    current: r.get(5)?,
                })
            })
            .optional()
            .map_err(to_err)
        })
    }

    /// Files whose current summary matches the request's words, best first,
    /// with a short excerpt of the summary. `any_word`: match any word
    /// (questions) instead of all of them (the search box).
    pub fn search_summaries(
        &self,
        request: &SearchRequest,
        any_word: bool,
        limit: u32,
    ) -> TrantorResult<Vec<SearchHit>> {
        let words = words_of(&request.query);
        let m = if any_word {
            any_words(&words)
        } else {
            (!words.is_empty()).then(|| {
                words
                    .iter()
                    .enumerate()
                    .map(|(i, w)| {
                        let q = format!("\"{}\"", w.replace('"', "\"\""));
                        if i + 1 == words.len() && w.chars().count() >= 2 {
                            format!("{q}*")
                        } else {
                            q
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
        };
        let Some(m) = m else {
            return Ok(Vec::new());
        };
        let q = crate::search::build(request)?;
        let mut vals = vec![Value::Text(m)];
        vals.extend(q.filter_params.iter().cloned());
        vals.push(Value::Integer(i64::from(limit)));
        self.read(|conn| {
            let sql = format!(
                "SELECT {FILE_COLUMNS}, f.name, snippet(fts_summaries, 0, '', '', '…', 24), \
                 bm25(fts_summaries) AS bm \
                 FROM fts_summaries JOIN summaries s ON s.file_id = fts_summaries.rowid \
                 JOIN files f ON f.id = s.file_id JOIN roots r ON r.id = f.root_id \
                 WHERE fts_summaries MATCH ? AND s.size = f.size AND s.mtime_ns IS f.mtime_ns \
                 AND {filter} ORDER BY bm, f.id LIMIT ?",
                filter = q.filter_sql
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(to_err)?;
            let mut rows = stmt
                .query(rusqlite::params_from_iter(vals))
                .map_err(to_err)?;
            let mut out = Vec::new();
            while let Some(row) = rows.next().map_err(to_err)? {
                let file = row_to_file(row)?;
                let name: String = row.get(FILE_COLUMN_COUNT).map_err(to_err)?;
                let excerpt: String = row.get(FILE_COLUMN_COUNT + 1).map_err(to_err)?;
                out.push(SearchHit {
                    detected_type: file.detected_type.clone(),
                    file_id: file.id,
                    root_id: file.root_id,
                    path: file.path,
                    display_path: file.display_path,
                    file_name: name,
                    modified_at: file.modified_at,
                    size_bytes: file.size_bytes,
                    state: file.state,
                    match_kind: MatchKind::Summary,
                    score: 0.5,
                    chunk_id: None,
                    excerpt: Some(excerpt).filter(|e| !e.is_empty()),
                    provenance: None,
                });
            }
            Ok(out)
        })
    }

    /// Best-matching chunk per file for any of the query's words (question
    /// retrieval for AI search), best first.
    pub fn match_chunks_any(
        &self,
        request: &SearchRequest,
        limit: u32,
    ) -> TrantorResult<Vec<ChunkMatch>> {
        let Some(m) = any_words(&words_of(&request.query)) else {
            return Ok(Vec::new());
        };
        let q = crate::search::build(request)?;
        let mut vals = vec![Value::Text(m)];
        vals.extend(q.filter_params.iter().cloned());
        vals.push(Value::Integer(i64::from(limit)));
        self.read(|conn| {
            let sql = format!(
                "WITH m AS MATERIALIZED (SELECT rowid AS cid, bm25(fts_chunks) AS bm \
                   FROM fts_chunks WHERE fts_chunks MATCH ?), \
                 best AS (SELECT er.file_id AS fid, c.id AS cid, min(m.bm) AS bm FROM m \
                   JOIN chunks c ON c.id = m.cid \
                   JOIN extraction_runs er ON er.id = c.extraction_run_id GROUP BY er.file_id) \
                 SELECT {FILE_COLUMNS}, f.name, c.id, c.text, c.byte_start, c.byte_end, \
                   c.page, c.slide, c.sheet \
                 FROM best b JOIN chunks c ON c.id = b.cid JOIN files f ON f.id = b.fid \
                 JOIN roots r ON r.id = f.root_id WHERE {filter} ORDER BY b.bm, f.id LIMIT ?",
                filter = q.filter_sql
            );
            let mut stmt = conn.prepare_cached(&sql).map_err(to_err)?;
            let mut rows = stmt
                .query(rusqlite::params_from_iter(vals))
                .map_err(to_err)?;
            let mut out = Vec::new();
            while let Some(r) = rows.next().map_err(to_err)? {
                let file = row_to_file(r)?;
                let n = FILE_COLUMN_COUNT;
                let start: i64 = r.get(n + 3).map_err(to_err)?;
                let end: i64 = r.get(n + 4).map_err(to_err)?;
                out.push(ChunkMatch {
                    file,
                    file_name: r.get(n).map_err(to_err)?,
                    chunk_id: ChunkId(r.get(n + 1).map_err(to_err)?),
                    text: r.get(n + 2).map_err(to_err)?,
                    provenance: Provenance {
                        byte_start: start.max(0) as u64,
                        byte_end: end.max(0) as u64,
                        page: r.get(n + 5).map_err(to_err)?,
                        slide: r.get(n + 6).map_err(to_err)?,
                        sheet: r.get(n + 7).map_err(to_err)?,
                    },
                });
            }
            Ok(out)
        })
    }

    /// Full text and position of one chunk.
    pub fn chunk_text(&self, chunk: ChunkId) -> TrantorResult<Option<(String, Provenance)>> {
        self.read(|conn| {
            conn.prepare_cached(
                "SELECT text, byte_start, byte_end, page, slide, sheet FROM chunks WHERE id = ?1",
            )
            .map_err(to_err)?
            .query_row(params![chunk.0], |r| {
                let start: i64 = r.get(1)?;
                let end: i64 = r.get(2)?;
                Ok((
                    r.get::<_, String>(0)?,
                    Provenance {
                        byte_start: start.max(0) as u64,
                        byte_end: end.max(0) as u64,
                        page: r.get(3)?,
                        slide: r.get(4)?,
                        sheet: r.get(5)?,
                    },
                ))
            })
            .optional()
            .map_err(to_err)
        })
    }
}
