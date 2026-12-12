//! Filename / path search (Phase 1, UC-01) and document content search
//! (Phase 2, UC-02): the [`SearchRepository`] port.
//!
//! [`SearchMode::Filename`] searches names and paths only. Every other mode
//! also searches extracted document text through `fts_chunks`; semantic
//! retrieval is layered on top by the app when a model is available.
//!
//! Every whitespace-separated term must occur (case-insensitively, as a
//! substring) in the file's root-relative path. Terms of three or more
//! characters are pre-filtered with the trigram FTS index; all terms are
//! then checked exactly with `instr`. Root, state and metadata filters are
//! applied in the same SQL statement, so excluded, missing and offline
//! files can never leak through a later UI step.
//!
//! Ranking: exact file name (with or without extension), then name match,
//! then content match (best BM25 chunk per file), then path-only match; ties
//! break on BM25, shorter name, then path, then id, so pagination is stable.
//! Content hits carry a short excerpt and the page/slide/sheet it came from.

use crate::clock::timestamp_to_ns;
use crate::codec::u64_col;
use crate::files::{FILE_COLUMN_COUNT, FILE_COLUMNS, row_to_file};
use crate::kinds::TYPE_KEY_SQL;
use crate::paths::normalize_key;
use crate::store::Store;
use crate::to_err;
use rusqlite::OptionalExtension;
use rusqlite::types::Value;
use trantor_domain::ports::SearchRepository;
use trantor_domain::{
    CancelToken, ChunkId, MatchKind, Provenance, SearchHit, SearchMode, SearchPage, SearchRequest,
    TrantorResult,
};

/// Trigram FTS needs at least three characters per term.
const MIN_FTS_TERM_CHARS: usize = 3;

pub(crate) struct Query {
    /// Root, state and metadata filters (shared by name and content paths).
    pub(crate) filter_sql: String,
    pub(crate) filter_params: Vec<Value>,
    /// Name/path match conditions.
    name_sql: String,
    name_params: Vec<Value>,
    rank_sql: String,
    rank_params: Vec<Value>,
    /// FTS5 query for document text, if the query has any word.
    content_match: Option<String>,
}

fn fts_phrase(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

pub(crate) fn build(request: &SearchRequest) -> TrantorResult<Query> {
    let folded = normalize_key(request.query.trim(), true);
    let terms: Vec<String> = folded.split_whitespace().map(str::to_owned).collect();
    let f = &request.filters;

    let mut conds: Vec<String> = vec!["f.state <> 'excluded'".into()];
    let mut params: Vec<Value> = Vec::new();
    if !f.include_non_present {
        conds.push("f.state IN ('present', 'unreadable') AND r.state <> 'offline'".into());
    }
    if !f.roots.is_empty() {
        let marks = vec!["?"; f.roots.len()].join(", ");
        conds.push(format!("f.root_id IN ({marks})"));
        params.extend(f.roots.iter().map(|r| Value::Integer(r.0)));
    }
    if !f.extensions.is_empty() {
        let marks = vec!["?"; f.extensions.len()].join(", ");
        conds.push(format!("{TYPE_KEY_SQL} IN ({marks})"));
        params.extend(
            f.extensions
                .iter()
                .map(|e| Value::Text(e.trim_start_matches('.').to_lowercase())),
        );
    }
    if let Some(t) = f.modified_after {
        conds.push("f.mtime_ns >= ?".into());
        params.push(Value::Integer(timestamp_to_ns(t)));
    }
    if let Some(t) = f.modified_before {
        conds.push("f.mtime_ns < ?".into());
        params.push(Value::Integer(timestamp_to_ns(t)));
    }
    if let Some(n) = f.min_size_bytes {
        conds.push("f.size >= ?".into());
        params.push(Value::Integer(u64_col(n)?));
    }
    if let Some(n) = f.max_size_bytes {
        conds.push("f.size <= ?".into());
        params.push(Value::Integer(u64_col(n)?));
    }
    let filter_count = conds.len();
    let filter_params_len = params.len();
    let fts: Vec<String> = terms
        .iter()
        .filter(|t| t.chars().count() >= MIN_FTS_TERM_CHARS)
        .map(|t| fts_phrase(t))
        .collect();
    if !fts.is_empty() {
        conds
            .push("f.id IN (SELECT rowid FROM files_name_fts WHERE files_name_fts MATCH ?)".into());
        params.push(Value::Text(fts.join(" AND ")));
    }
    for t in &terms {
        conds.push("instr(f.rel_key, ?) > 0".into());
        params.push(Value::Text(t.clone()));
    }

    // 0 = exact name (or name without extension), 1 = all terms in the name,
    // 2 = path only.
    let mut rank_params = vec![
        Value::Text(folded.clone()),
        Value::Text(folded.clone()),
        Value::Text(format!("{folded}.")),
        Value::Text(folded.clone()),
    ];
    let name_terms = if terms.is_empty() {
        "0".to_owned()
    } else {
        rank_params.extend(terms.iter().map(|t| Value::Text(t.clone())));
        vec!["instr(f.name_key, ?) > 0"; terms.len()].join(" AND ")
    };
    let rank_sql = format!(
        "CASE WHEN f.name_key = ? \
         OR (substr(f.name_key, 1, length(?) + 1) = ? \
             AND instr(substr(f.name_key, length(?) + 2), '.') = 0) THEN 0 \
         WHEN {name_terms} THEN 1 ELSE 2 END"
    );
    let name_conds = conds.split_off(filter_count);
    let name_params = params.split_off(filter_params_len);
    Ok(Query {
        filter_sql: conds.join(" AND "),
        filter_params: params,
        name_sql: if name_conds.is_empty() {
            "1".into()
        } else {
            name_conds.join(" AND ")
        },
        name_params,
        rank_sql,
        rank_params,
        content_match: content_match(&folded),
    })
}

/// FTS5 query for document text: every word must occur (AND); the last
/// word also matches as a prefix so results follow typing. Words are
/// quoted, so FTS operators typed by the user are treated as text.
fn content_match(folded: &str) -> Option<String> {
    let words: Vec<&str> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let last = words.len().checked_sub(1)?;
    Some(
        words
            .iter()
            .enumerate()
            .map(|(i, w)| {
                if i == last && w.chars().count() >= 2 {
                    format!("\"{w}\"*")
                } else {
                    format!("\"{w}\"")
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
    )
}

impl SearchRepository for Store {
    fn find(&self, request: &SearchRequest, cancel: &CancelToken) -> TrantorResult<SearchPage> {
        request.validate()?;
        cancel.check()?;
        let q = build(request)?;
        let with_content = request.mode != SearchMode::Filename && q.content_match.is_some();
        let content_cte = if with_content {
            format!(
                "SELECT f.id AS fid, 2 AS tier, c.id AS chunk_id, min(m.bm) AS bm \
                 FROM fts_m m JOIN chunks c ON c.id = m.cid \
                 JOIN extraction_runs er ON er.id = c.extraction_run_id \
                 JOIN files f ON f.id = er.file_id JOIN roots r ON r.id = f.root_id \
                 WHERE {filter} GROUP BY f.id",
                filter = q.filter_sql
            )
        } else {
            "SELECT NULL AS fid, 2 AS tier, NULL AS chunk_id, 0.0 AS bm WHERE 0".to_owned()
        };
        // Tiers: 0 exact name, 1 name, 2 content, 3 path only.
        let cte = format!(
            "WITH {fts_cte} name_hits AS ( \
               SELECT f.id AS fid, {rank} AS tier, NULL AS chunk_id, 0.0 AS bm \
               FROM files f JOIN roots r ON r.id = f.root_id WHERE {filter} AND {name}), \
             content_hits AS ({content_cte}), \
             hits AS ( \
               SELECT fid, CASE WHEN tier = 2 THEN 3 ELSE tier END AS tier, chunk_id, bm \
               FROM name_hits WHERE tier < 2 OR fid NOT IN (SELECT fid FROM content_hits) \
               UNION ALL \
               SELECT fid, tier, chunk_id, bm FROM content_hits \
               WHERE fid NOT IN (SELECT fid FROM name_hits WHERE tier < 2))",
            rank = q.rank_sql,
            filter = q.filter_sql,
            name = q.name_sql,
            // Materialised so bm25() runs in the FTS query itself.
            fts_cte = if with_content {
                "fts_m AS MATERIALIZED (SELECT rowid AS cid, bm25(fts_chunks) AS bm \
                 FROM fts_chunks WHERE fts_chunks MATCH ?),"
            } else {
                ""
            },
        );
        let mut cte_params = Vec::new();
        if with_content {
            cte_params.push(Value::Text(q.content_match.clone().unwrap_or_default()));
        }
        cte_params.extend(q.rank_params.iter().cloned());
        cte_params.extend(q.filter_params.iter().cloned());
        cte_params.extend(q.name_params.iter().cloned());
        if with_content {
            cte_params.extend(q.filter_params.iter().cloned());
        }

        let (hits, total, index_incomplete) = self.read(|conn| {
            let sql = format!(
                "{cte} SELECT {FILE_COLUMNS}, f.name, h.tier, h.chunk_id \
                 FROM hits h JOIN files f ON f.id = h.fid JOIN roots r ON r.id = f.root_id \
                 ORDER BY h.tier, h.bm, length(f.name_key), f.rel_key, f.id LIMIT ? OFFSET ?"
            );
            let mut params = cte_params.clone();
            params.push(Value::Integer(i64::from(request.limit)));
            params.push(Value::Integer(i64::from(request.offset)));
            let mut stmt = conn.prepare_cached(&sql).map_err(to_err)?;
            let mut rows = stmt
                .query(rusqlite::params_from_iter(params))
                .map_err(to_err)?;
            let mut hits = Vec::new();
            while let Some(row) = rows.next().map_err(to_err)? {
                let file = row_to_file(row)?;
                let name: String = row.get(FILE_COLUMN_COUNT).map_err(to_err)?;
                let tier: i64 = row.get(FILE_COLUMN_COUNT + 1).map_err(to_err)?;
                let chunk: Option<i64> = row.get(FILE_COLUMN_COUNT + 2).map_err(to_err)?;
                let (match_kind, score) = match tier {
                    0 => (MatchKind::ExactFilename, 1.0),
                    1 => (MatchKind::Filename, 0.7),
                    2 => (MatchKind::Content, 0.55),
                    _ => (MatchKind::Path, 0.4),
                };
                hits.push(SearchHit {
                    detected_type: file.detected_type.clone(),
                    file_id: file.id,
                    root_id: file.root_id,
                    path: file.path,
                    display_path: file.display_path,
                    file_name: name,
                    modified_at: file.modified_at,
                    size_bytes: file.size_bytes,
                    state: file.state,
                    match_kind,
                    score,
                    chunk_id: chunk.map(ChunkId),
                    excerpt: None,
                    provenance: None,
                });
            }
            cancel.check()?;
            if let Some(m) = q.content_match.as_deref().filter(|_| with_content) {
                for hit in hits.iter_mut().filter(|h| h.chunk_id.is_some()) {
                    let (excerpt, provenance) = excerpt(conn, m, hit.chunk_id.map_or(0, |c| c.0))?;
                    hit.excerpt = excerpt;
                    hit.provenance = provenance;
                }
            }

            let total: i64 = conn
                .prepare_cached(&format!("{cte} SELECT COUNT(*) FROM hits"))
                .map_err(to_err)?
                .query_row(rusqlite::params_from_iter(cte_params.iter()), |r| r.get(0))
                .map_err(to_err)?;

            // Results are incomplete while any root in scope has never
            // finished a scan or has one in progress, or (for content
            // search) documents are still waiting for extraction.
            let roots = &request.filters.roots;
            let scope = if roots.is_empty() {
                String::new()
            } else {
                format!(" AND id IN ({})", vec!["?"; roots.len()].join(", "))
            };
            let file_scope = scope.replace(" AND id IN", " AND f.root_id IN");
            let pending = if with_content {
                format!(
                    " OR EXISTS (SELECT 1 FROM files f WHERE f.extract_status = 'pending' \
                     AND f.skip_reason IS NULL AND f.state = 'present' \
                     AND f.ext IN ({exts}){file_scope})",
                    exts = CONTENT_EXTENSIONS_SQL
                )
            } else {
                String::new()
            };
            let mut scope_params: Vec<i64> = roots.iter().map(|r| r.0).collect();
            if with_content {
                scope_params.extend(roots.iter().map(|r| r.0));
            }
            let incomplete: bool = conn
                .prepare_cached(&format!(
                    "SELECT EXISTS (SELECT 1 FROM roots WHERE \
                     (state IN ('not_scanned', 'scanning') \
                      OR last_complete_generation < scan_generation){scope}){pending}"
                ))
                .map_err(to_err)?
                .query_row(rusqlite::params_from_iter(scope_params), |r| r.get(0))
                .map_err(to_err)?;
            Ok((hits, total, incomplete))
        })?;
        Ok(SearchPage {
            hits,
            total: u64::try_from(total).ok(),
            // Semantic retrieval is merged in by the app when available.
            mode_used: if with_content {
                SearchMode::Keyword
            } else {
                SearchMode::Filename
            },
            index_incomplete,
        })
    }
}

/// Which matches [`Store::find_from`] and [`Store::count_by_extension`]
/// return. Unlike [`SearchRepository::find`], the two are independent: a
/// file whose name and text both match appears in each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HitSource {
    /// Every query word in the file name or its folder path (exact name
    /// first, then name, then path-only).
    Names,
    /// Every query word in the document text (best BM25 chunk first).
    Content,
}

/// Name-or-text hits of `q` as `(fid, tier, chunk_id, bm)` rows, with the
/// parameters to bind, for one source.
fn source_cte(q: &Query, source: HitSource) -> Option<(String, Vec<Value>)> {
    match source {
        HitSource::Names => {
            let sql = format!(
                "hits AS (SELECT f.id AS fid, {rank} AS tier, NULL AS chunk_id, 0.0 AS bm \
                 FROM files f JOIN roots r ON r.id = f.root_id WHERE {filter} AND {name})",
                rank = q.rank_sql,
                filter = q.filter_sql,
                name = q.name_sql,
            );
            let mut params = q.rank_params.clone();
            params.extend(q.filter_params.iter().cloned());
            params.extend(q.name_params.iter().cloned());
            Some((sql, params))
        }
        HitSource::Content => {
            let m = q.content_match.clone()?;
            let sql = format!(
                "fts_m AS MATERIALIZED (SELECT rowid AS cid, bm25(fts_chunks) AS bm \
                 FROM fts_chunks WHERE fts_chunks MATCH ?), \
                 hits AS (SELECT f.id AS fid, 2 AS tier, c.id AS chunk_id, min(m.bm) AS bm \
                 FROM fts_m m JOIN chunks c ON c.id = m.cid \
                 JOIN extraction_runs er ON er.id = c.extraction_run_id \
                 JOIN files f ON f.id = er.file_id JOIN roots r ON r.id = f.root_id \
                 WHERE {filter} GROUP BY f.id)",
                filter = q.filter_sql
            );
            let mut params = vec![Value::Text(m)];
            params.extend(q.filter_params.iter().cloned());
            Some((sql, params))
        }
    }
}

/// Add "extension not in this list" to the shared filter (the "Others"
/// file type). Files without an extension are kept.
fn exclude_extensions_into(q: &mut Query, exclude: &[String]) {
    if exclude.is_empty() {
        return;
    }
    let marks = vec!["?"; exclude.len()].join(", ");
    q.filter_sql.push_str(&format!(
        " AND ({TYPE_KEY_SQL} IS NULL OR {TYPE_KEY_SQL} NOT IN ({marks}))"
    ));
    q.filter_params
        .extend(exclude.iter().map(|e| Value::Text(e.to_lowercase())));
}

impl Store {
    /// Matches of one [`HitSource`] only, honouring every request filter
    /// plus `exclude_extensions`. `request.mode` is ignored. A query with
    /// no word gives no content hits.
    pub fn find_from(
        &self,
        request: &SearchRequest,
        source: HitSource,
        exclude_extensions: &[String],
        cancel: &CancelToken,
    ) -> TrantorResult<SearchPage> {
        request.validate()?;
        cancel.check()?;
        let mut q = build(request)?;
        exclude_extensions_into(&mut q, exclude_extensions);
        let mode_used = match source {
            HitSource::Names => SearchMode::Filename,
            HitSource::Content => SearchMode::Keyword,
        };
        let Some((cte, cte_params)) = source_cte(&q, source) else {
            return Ok(SearchPage {
                hits: Vec::new(),
                total: Some(0),
                mode_used,
                index_incomplete: false,
            });
        };
        let (hits, total) = self.read(|conn| {
            let sql = format!(
                "WITH {cte} SELECT {FILE_COLUMNS}, f.name, h.tier, h.chunk_id \
                 FROM hits h JOIN files f ON f.id = h.fid JOIN roots r ON r.id = f.root_id \
                 ORDER BY h.tier, h.bm, length(f.name_key), f.rel_key, f.id LIMIT ? OFFSET ?"
            );
            let mut params = cte_params.clone();
            params.push(Value::Integer(i64::from(request.limit)));
            params.push(Value::Integer(i64::from(request.offset)));
            let mut stmt = conn.prepare_cached(&sql).map_err(to_err)?;
            let mut rows = stmt
                .query(rusqlite::params_from_iter(params))
                .map_err(to_err)?;
            let mut hits = Vec::new();
            while let Some(row) = rows.next().map_err(to_err)? {
                let file = row_to_file(row)?;
                let name: String = row.get(FILE_COLUMN_COUNT).map_err(to_err)?;
                let tier: i64 = row.get(FILE_COLUMN_COUNT + 1).map_err(to_err)?;
                let chunk: Option<i64> = row.get(FILE_COLUMN_COUNT + 2).map_err(to_err)?;
                let (match_kind, score) = match (source, tier) {
                    (HitSource::Content, _) => (MatchKind::Content, 0.55),
                    (_, 0) => (MatchKind::ExactFilename, 1.0),
                    (_, 1) => (MatchKind::Filename, 0.7),
                    _ => (MatchKind::Path, 0.4),
                };
                hits.push(SearchHit {
                    detected_type: file.detected_type.clone(),
                    file_id: file.id,
                    root_id: file.root_id,
                    path: file.path,
                    display_path: file.display_path,
                    file_name: name,
                    modified_at: file.modified_at,
                    size_bytes: file.size_bytes,
                    state: file.state,
                    match_kind,
                    score,
                    chunk_id: chunk.map(ChunkId),
                    excerpt: None,
                    provenance: None,
                });
            }
            cancel.check()?;
            if source == HitSource::Content
                && let Some(m) = q.content_match.as_deref()
            {
                for hit in hits.iter_mut().filter(|h| h.chunk_id.is_some()) {
                    let (excerpt, provenance) = excerpt(conn, m, hit.chunk_id.map_or(0, |c| c.0))?;
                    hit.excerpt = excerpt;
                    hit.provenance = provenance;
                }
            }
            let total: i64 = conn
                .prepare_cached(&format!("WITH {cte} SELECT COUNT(*) FROM hits"))
                .map_err(to_err)?
                .query_row(rusqlite::params_from_iter(cte_params.iter()), |r| r.get(0))
                .map_err(to_err)?;
            Ok((hits, total))
        })?;
        Ok(SearchPage {
            hits,
            total: u64::try_from(total).ok(),
            mode_used,
            index_incomplete: false,
        })
    }

    /// How many files of one [`HitSource`] match, per lowercase extension
    /// (`None` = no extension), for every match rather than one page.
    pub fn count_by_extension(
        &self,
        request: &SearchRequest,
        source: HitSource,
    ) -> TrantorResult<Vec<(Option<String>, u64)>> {
        request.validate()?;
        let q = build(request)?;
        let Some((cte, params)) = source_cte(&q, source) else {
            return Ok(Vec::new());
        };
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached(&format!(
                    "WITH {cte} SELECT {TYPE_KEY_SQL} AS t, COUNT(*) FROM hits h \
                     JOIN files f ON f.id = h.fid GROUP BY t ORDER BY t"
                ))
                .map_err(to_err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params), |r| {
                    Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(to_err)?;
            rows.map(|r| {
                r.map(|(e, n)| (e, u64::try_from(n).unwrap_or(0)))
                    .map_err(to_err)
            })
            .collect()
        })
    }
}

/// Extensions the content extractor reads, as an SQL list (kept in step
/// with `trantor_extract::SUPPORTED_EXTENSIONS`; storage does not depend
/// on the extractor crate).
const CONTENT_EXTENSIONS_SQL: &str = "'txt', 'md', 'markdown', 'csv', 'tsv', 'log', 'eml', \
    'json', 'xml', 'html', 'htm', 'docx', 'docm', 'pptx', 'pptm', 'odt', 'odp', 'xlsx', \
    'xlsm', 'xlsb', 'xls', 'ods', 'pdf'";

/// Short highlighted-free excerpt around the match in one chunk, plus where
/// the chunk sits in its document.
fn excerpt(
    conn: &rusqlite::Connection,
    fts_query: &str,
    chunk: i64,
) -> TrantorResult<(Option<String>, Option<Provenance>)> {
    let row = conn
        .prepare_cached(
            "SELECT snippet(fts_chunks, 0, '', '', '…', 24), c.byte_start, c.byte_end, \
             c.page, c.slide, c.sheet FROM fts_chunks JOIN chunks c ON c.id = fts_chunks.rowid \
             WHERE fts_chunks MATCH ?1 AND fts_chunks.rowid = ?2",
        )
        .map_err(to_err)?
        .query_row(rusqlite::params![fts_query, chunk], |r| {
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
        .map_err(to_err)?;
    Ok(match row {
        Some((text, prov)) => {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            (Some(text).filter(|t| !t.is_empty()), Some(prov))
        }
        None => (None, None),
    })
}
