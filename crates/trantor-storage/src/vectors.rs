//! Vector storage and semantic retrieval (Phase 3, ADR-0002 §7).
//!
//! Each embedding model gets a namespace and a sqlite-vec `vec0` table
//! (`vec_ns_<id>`, exact cosine KNN). Embeddings are content-keyed (the
//! chunk's `text_hash`), so root, state and exclusion filters cannot live in
//! the vector table: KNN over-fetches, candidates are joined back through
//! `chunks → extraction_runs → files → roots` with the same filters as
//! keyword search, and the KNN is repeated with a larger `k` while too few
//! candidates survive. Exclusion correctness therefore never depends on the
//! vector index.

use crate::files::{FILE_COLUMN_COUNT, FILE_COLUMNS, row_to_file};
use crate::search::build;
use crate::store::Store;
use crate::to_err;
use rusqlite::types::Value;
use rusqlite::{OptionalExtension, params};
use trantor_domain::{
    CancelToken, ChunkId, ErrorKind, FileRecord, Provenance, SearchRequest, TrantorError,
    TrantorResult,
};

/// A registered vector space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamespaceId(pub i64);

/// One file found by semantic search, with its best-matching chunk.
#[derive(Debug, Clone, PartialEq)]
pub struct SemanticHit {
    pub file: FileRecord,
    pub file_name: String,
    pub chunk_id: ChunkId,
    /// Cosine similarity of the best chunk (1 = identical direction).
    pub similarity: f32,
    pub excerpt: String,
    pub provenance: Provenance,
}

/// Embedding progress for one namespace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EmbeddingCounts {
    /// Distinct chunk texts with a vector.
    pub embedded: u64,
    /// Distinct chunk texts of present files still without one.
    pub pending: u64,
}

/// Largest KNN `k` tried before giving up on finding more survivors.
const MAX_K: usize = 4096;

/// Register sqlite-vec for every connection opened after this call.
#[cfg(feature = "vectors-sqlite-vec")]
pub(crate) fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        // SAFETY: `sqlite3_vec_init` is sqlite-vec's extension entry point
        // with the signature SQLite expects for auto extensions; it is
        // statically linked, so the pointer stays valid for the process.
        // This is the only unsafe code in Trantor (ADR-0002 §7).
        #[allow(unsafe_code)]
        unsafe {
            rusqlite::ffi::sqlite3_auto_extension(Some(std::mem::transmute::<
                *const (),
                unsafe extern "C" fn(
                    *mut rusqlite::ffi::sqlite3,
                    *mut *mut std::os::raw::c_char,
                    *const rusqlite::ffi::sqlite3_api_routines,
                ) -> std::os::raw::c_int,
            >(
                sqlite_vec::sqlite3_vec_init as *const (),
            )));
        }
    });
}

#[cfg(not(feature = "vectors-sqlite-vec"))]
pub(crate) fn register() {}

/// Whether vector search is compiled in.
#[must_use]
pub const fn vectors_available() -> bool {
    cfg!(feature = "vectors-sqlite-vec")
}

fn unavailable() -> TrantorError {
    TrantorError::unsupported("this build has no vector support (vectors-sqlite-vec feature off)")
}

fn table(ns: NamespaceId) -> String {
    format!("vec_ns_{}", ns.0)
}

fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

impl Store {
    /// sqlite-vec version string, if compiled in (for `doctor`).
    pub fn vec_version(&self) -> TrantorResult<Option<String>> {
        if !vectors_available() {
            return Ok(None);
        }
        self.read(|c| {
            c.query_row("SELECT vec_version()", [], |r| r.get(0))
                .map(Some)
                .map_err(to_err)
        })
    }

    /// Get or create the text namespace for a model and make sure its
    /// vector table exists. A model whose dimension changed under the same
    /// id/version is refused (bump the version instead).
    pub fn text_namespace(
        &self,
        model_id: &str,
        model_version: &str,
        dimension: usize,
    ) -> TrantorResult<NamespaceId> {
        if !vectors_available() {
            return Err(unavailable());
        }
        let now = self.now_ms();
        let dim = i64::try_from(dimension).map_err(|_| TrantorError::internal("dimension"))?;
        self.write(|tx| {
            let existing: Option<(i64, i64)> = tx
                .query_row(
                    "SELECT id, dimension FROM vector_namespaces \
                     WHERE model_id = ?1 AND model_version = ?2 AND modality = 'text'",
                    params![model_id, model_version],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(to_err)?;
            let id = match existing {
                Some((id, d)) if d == dim => id,
                Some((_, d)) => {
                    return Err(TrantorError::new(
                        ErrorKind::Config,
                        format!("model {model_id} now has {dim} dimensions, index has {d}"),
                    ));
                }
                None => {
                    tx.execute(
                        "INSERT INTO vector_namespaces (model_id, model_version, modality, \
                         dimension, created_at) VALUES (?1, ?2, 'text', ?3, ?4)",
                        params![model_id, model_version, dim, now],
                    )
                    .map_err(to_err)?;
                    tx.last_insert_rowid()
                }
            };
            tx.execute_batch(&format!(
                "CREATE VIRTUAL TABLE IF NOT EXISTS {} USING vec0(\
                 embedding float[{dim}] distance_metric=cosine)",
                table(NamespaceId(id))
            ))
            .map_err(to_err)?;
            Ok(NamespaceId(id))
        })
    }

    /// Up to `limit` distinct chunk texts of present, non-excluded files
    /// that have no vector in `ns` yet: `(text_hash, text)`.
    pub fn chunks_to_embed(
        &self,
        ns: NamespaceId,
        limit: u32,
    ) -> TrantorResult<Vec<([u8; 32], String)>> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT c.text_hash, min(c.text) FROM chunks c \
                     JOIN extraction_runs er ON er.id = c.extraction_run_id \
                     JOIN files f ON f.id = er.file_id JOIN roots r ON r.id = f.root_id \
                     WHERE f.state = 'present' AND r.state <> 'offline' \
                     AND NOT EXISTS (SELECT 1 FROM embeddings e WHERE e.namespace_id = ?1 \
                       AND e.source_kind = 'chunk' AND e.source_hash = c.text_hash) \
                     GROUP BY c.text_hash LIMIT ?2",
                )
                .map_err(to_err)?;
            let mut rows = stmt.query(params![ns.0, limit]).map_err(to_err)?;
            let mut out = Vec::new();
            while let Some(r) = rows.next().map_err(to_err)? {
                let h: Vec<u8> = r.get(0).map_err(to_err)?;
                if let Ok(h) = <[u8; 32]>::try_from(h.as_slice()) {
                    out.push((h, r.get(1).map_err(to_err)?));
                }
            }
            Ok(out)
        })
    }

    /// Name of a present file that holds this chunk text (for progress
    /// display; any one when the text is shared).
    pub fn chunk_file_name(&self, text_hash: &[u8; 32]) -> TrantorResult<Option<String>> {
        self.read(|conn| {
            conn.query_row(
                "SELECT f.name FROM chunks c \
                 JOIN extraction_runs er ON er.id = c.extraction_run_id \
                 JOIN files f ON f.id = er.file_id \
                 WHERE c.text_hash = ?1 AND f.state = 'present' LIMIT 1",
                params![text_hash.as_slice()],
                |r| r.get(0),
            )
            .optional()
            .map_err(to_err)
        })
    }

    /// Store vectors for chunk texts, in one transaction. Already stored
    /// hashes are skipped.
    pub fn save_chunk_embeddings(
        &self,
        ns: NamespaceId,
        items: &[([u8; 32], Vec<f32>)],
    ) -> TrantorResult<u64> {
        if !vectors_available() {
            return Err(unavailable());
        }
        let now = self.now_ms();
        let insert_vec = format!(
            "INSERT INTO {} (rowid, embedding) VALUES (?1, ?2)",
            table(ns)
        );
        self.write(|tx| {
            let mut n = 0;
            for (hash, v) in items {
                let added = tx
                    .prepare_cached(
                        "INSERT OR IGNORE INTO embeddings (namespace_id, source_kind, \
                         source_hash, created_at) VALUES (?1, 'chunk', ?2, ?3)",
                    )
                    .map_err(to_err)?
                    .execute(params![ns.0, hash.as_slice(), now])
                    .map_err(to_err)?;
                if added == 0 {
                    continue;
                }
                let id = tx.last_insert_rowid();
                tx.prepare_cached(&insert_vec)
                    .map_err(to_err)?
                    .execute(params![id, to_blob(v)])
                    .map_err(to_err)?;
                n += 1;
            }
            Ok(n)
        })
    }

    /// Progress of embedding for `ns`.
    pub fn embedding_counts(&self, ns: NamespaceId) -> TrantorResult<EmbeddingCounts> {
        self.read(|conn| {
            let embedded: i64 = conn
                .query_row(
                    "SELECT count(*) FROM embeddings WHERE namespace_id = ?1",
                    params![ns.0],
                    |r| r.get(0),
                )
                .map_err(to_err)?;
            let pending: i64 = conn
                .query_row(
                    "SELECT count(DISTINCT c.text_hash) FROM chunks c \
                     JOIN extraction_runs er ON er.id = c.extraction_run_id \
                     JOIN files f ON f.id = er.file_id JOIN roots r ON r.id = f.root_id \
                     WHERE f.state = 'present' AND r.state <> 'offline' \
                     AND NOT EXISTS (SELECT 1 FROM embeddings e WHERE e.namespace_id = ?1 \
                       AND e.source_kind = 'chunk' AND e.source_hash = c.text_hash)",
                    params![ns.0],
                    |r| r.get(0),
                )
                .map_err(to_err)?;
            Ok(EmbeddingCounts {
                embedded: embedded.max(0) as u64,
                pending: pending.max(0) as u64,
            })
        })
    }

    /// Delete vectors no chunk refers to any more (after edits/removals).
    pub fn delete_unreferenced_embeddings(&self, ns: NamespaceId) -> TrantorResult<u64> {
        let del_vec = format!(
            "DELETE FROM {} WHERE rowid IN (SELECT e.id FROM embeddings e \
             WHERE e.namespace_id = ?1 AND NOT EXISTS \
             (SELECT 1 FROM chunks c WHERE c.text_hash = e.source_hash))",
            table(ns)
        );
        self.write(|tx| {
            tx.execute(&del_vec, params![ns.0]).map_err(to_err)?;
            let n = tx
                .execute(
                    "DELETE FROM embeddings WHERE namespace_id = ?1 AND NOT EXISTS \
                     (SELECT 1 FROM chunks c WHERE c.text_hash = embeddings.source_hash)",
                    params![ns.0],
                )
                .map_err(to_err)?;
            Ok(n as u64)
        })
    }

    /// Files whose chunks are nearest to `query` (a vector from the same
    /// model), best first, at most `limit`, with similarity at least
    /// `min_similarity`. The request's root, type, date, size and state
    /// filters apply; its text is ignored.
    pub fn semantic_search(
        &self,
        ns: NamespaceId,
        query: &[f32],
        request: &SearchRequest,
        limit: usize,
        min_similarity: f32,
        cancel: &CancelToken,
    ) -> TrantorResult<Vec<SemanticHit>> {
        if !vectors_available() {
            return Err(unavailable());
        }
        let q = build(request)?;
        let blob = to_blob(query);
        let knn = format!(
            "SELECT rowid, distance FROM {} WHERE embedding MATCH ?1 AND k = ?2",
            table(ns)
        );
        let join = format!(
            "WITH cand AS (SELECT json_extract(value, '$[0]') AS eid, \
               json_extract(value, '$[1]') AS dist FROM json_each(?)), \
             best AS (SELECT f.id AS fid, c.id AS cid, min(cand.dist) AS dist \
               FROM cand JOIN embeddings e ON e.id = cand.eid \
               JOIN chunks c ON c.text_hash = e.source_hash \
               JOIN extraction_runs er ON er.id = c.extraction_run_id \
               JOIN files f ON f.id = er.file_id JOIN roots r ON r.id = f.root_id \
               WHERE {filter} GROUP BY f.id) \
             SELECT {FILE_COLUMNS}, f.name, best.cid, best.dist, c.text, c.byte_start, \
               c.byte_end, c.page, c.slide, c.sheet \
             FROM best JOIN files f ON f.id = best.fid JOIN roots r ON r.id = f.root_id \
             JOIN chunks c ON c.id = best.cid \
             WHERE best.dist <= ? ORDER BY best.dist, f.id LIMIT ?",
            filter = q.filter_sql
        );
        let max_dist = f64::from(1.0 - min_similarity);
        self.read(|conn| {
            let mut k = (limit * 4).clamp(200, MAX_K);
            loop {
                cancel.check()?;
                let mut stmt = conn.prepare_cached(&knn).map_err(to_err)?;
                let cands: Vec<(i64, f64)> = stmt
                    .query_map(params![blob, k as i64], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(to_err)?
                    .collect::<Result<_, _>>()
                    .map_err(to_err)?;
                let exhausted = cands.len() < k;
                let json = serde_json::to_string(&cands)
                    .map_err(|e| TrantorError::internal(e.to_string()))?;
                let mut params: Vec<Value> = vec![Value::Text(json)];
                params.extend(q.filter_params.iter().cloned());
                params.push(Value::Real(max_dist));
                params.push(Value::Integer(limit as i64));
                let mut stmt = conn.prepare_cached(&join).map_err(to_err)?;
                let mut rows = stmt
                    .query(rusqlite::params_from_iter(params))
                    .map_err(to_err)?;
                let mut hits = Vec::new();
                while let Some(r) = rows.next().map_err(to_err)? {
                    let n = FILE_COLUMN_COUNT;
                    let file = row_to_file(r)?;
                    let dist: f64 = r.get(n + 2).map_err(to_err)?;
                    let text: String = r.get(n + 3).map_err(to_err)?;
                    let start: i64 = r.get(n + 4).map_err(to_err)?;
                    let end: i64 = r.get(n + 5).map_err(to_err)?;
                    hits.push(SemanticHit {
                        file,
                        file_name: r.get(n).map_err(to_err)?,
                        chunk_id: ChunkId(r.get(n + 1).map_err(to_err)?),
                        similarity: (1.0 - dist) as f32,
                        excerpt: excerpt(&text, 240),
                        provenance: Provenance {
                            byte_start: start.max(0) as u64,
                            byte_end: end.max(0) as u64,
                            page: r.get(n + 6).map_err(to_err)?,
                            slide: r.get(n + 7).map_err(to_err)?,
                            sheet: r.get(n + 8).map_err(to_err)?,
                        },
                    });
                }
                // Enough survivors, or nothing more to fetch: done.
                if hits.len() >= limit || exhausted || k >= MAX_K {
                    return Ok(hits);
                }
                k = (k * 4).min(MAX_K);
            }
        })
    }

    /// Read a setting.
    pub fn setting(&self, key: &str) -> TrantorResult<Option<String>> {
        self.read(|c| {
            c.query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(to_err)
        })
    }

    /// Write (or with `None`, remove) a setting.
    pub fn set_setting(&self, key: &str, value: Option<&str>) -> TrantorResult<()> {
        let now = self.now_ms();
        self.write(|tx| {
            match value {
                Some(v) => tx.execute(
                    "INSERT INTO app_settings (key, value, updated_at) VALUES (?1, ?2, ?3) \
                     ON CONFLICT (key) DO UPDATE SET value = ?2, updated_at = ?3",
                    params![key, v, now],
                ),
                None => tx.execute("DELETE FROM app_settings WHERE key = ?1", params![key]),
            }
            .map_err(to_err)?;
            Ok(())
        })
    }
}

/// First `max` bytes of a chunk, cut at a word boundary, whitespace folded.
fn excerpt(text: &str, max: usize) -> String {
    let folded = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.len() <= max {
        return folded;
    }
    let mut cut = max;
    while !folded.is_char_boundary(cut) {
        cut -= 1;
    }
    let cut = folded[..cut].rfind(' ').unwrap_or(cut);
    format!("{}…", &folded[..cut])
}
