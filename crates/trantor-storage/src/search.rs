//! Filename / path search (Phase 1, UC-01): the [`SearchRepository`] port.
//!
//! Every whitespace-separated term must occur (case-insensitively, as a
//! substring) in the file's root-relative path. Terms of three or more
//! characters are pre-filtered with the trigram FTS index; all terms are
//! then checked exactly with `instr`. Root, state and metadata filters are
//! applied in the same SQL statement, so excluded, missing and offline
//! files can never leak through a later UI step.
//!
//! Ranking: exact file name (with or without extension), then name match,
//! then path-only match; ties break on shorter name, then path, then id, so
//! pagination is stable.

use crate::clock::timestamp_to_ns;
use crate::codec::u64_col;
use crate::files::{FILE_COLUMN_COUNT, FILE_COLUMNS, row_to_file};
use crate::paths::normalize_key;
use crate::store::Store;
use crate::to_err;
use rusqlite::types::Value;
use trantor_domain::ports::SearchRepository;
use trantor_domain::{
    CancelToken, MatchKind, SearchHit, SearchMode, SearchPage, SearchRequest, TrantorResult,
};

/// Trigram FTS needs at least three characters per term.
const MIN_FTS_TERM_CHARS: usize = 3;

struct Query {
    where_sql: String,
    params: Vec<Value>,
    rank_sql: String,
    rank_params: Vec<Value>,
}

fn fts_phrase(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn build(request: &SearchRequest) -> TrantorResult<Query> {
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
        conds.push(format!("f.ext IN ({marks})"));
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
    Ok(Query {
        where_sql: conds.join(" AND "),
        params,
        rank_sql,
        rank_params,
    })
}

impl SearchRepository for Store {
    fn find(&self, request: &SearchRequest, cancel: &CancelToken) -> TrantorResult<SearchPage> {
        request.validate()?;
        cancel.check()?;
        let q = build(request)?;
        let (hits, total, index_incomplete) = self.read(|conn| {
            let sql = format!(
                "SELECT {FILE_COLUMNS}, f.name, {rank} AS rank \
                 FROM files f JOIN roots r ON r.id = f.root_id \
                 WHERE {where_sql} \
                 ORDER BY rank, length(f.name_key), f.rel_key, f.id LIMIT ? OFFSET ?",
                rank = q.rank_sql,
                where_sql = q.where_sql,
            );
            let mut params = q.rank_params.clone();
            params.extend(q.params.iter().cloned());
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
                let rank: i64 = row.get(FILE_COLUMN_COUNT + 1).map_err(to_err)?;
                let (match_kind, score) = match rank {
                    0 => (MatchKind::ExactFilename, 1.0),
                    1 => (MatchKind::Filename, 0.7),
                    _ => (MatchKind::Path, 0.4),
                };
                hits.push(SearchHit {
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
                    chunk_id: None,
                    excerpt: None,
                    provenance: None,
                });
            }
            cancel.check()?;

            let total: i64 = conn
                .prepare_cached(&format!(
                    "SELECT COUNT(*) FROM files f JOIN roots r ON r.id = f.root_id WHERE {}",
                    q.where_sql
                ))
                .map_err(to_err)?
                .query_row(rusqlite::params_from_iter(q.params.iter()), |r| r.get(0))
                .map_err(to_err)?;

            // Results are incomplete while any root in scope has never
            // finished a scan or has one in progress.
            let roots = &request.filters.roots;
            let scope = if roots.is_empty() {
                String::new()
            } else {
                format!(" AND id IN ({})", vec!["?"; roots.len()].join(", "))
            };
            let incomplete: bool = conn
                .prepare_cached(&format!(
                    "SELECT EXISTS (SELECT 1 FROM roots WHERE \
                     (state IN ('not_scanned', 'scanning') \
                      OR last_complete_generation < scan_generation){scope})"
                ))
                .map_err(to_err)?
                .query_row(rusqlite::params_from_iter(roots.iter().map(|r| r.0)), |r| {
                    r.get(0)
                })
                .map_err(to_err)?;
            Ok((hits, total, incomplete))
        })?;
        Ok(SearchPage {
            hits,
            total: u64::try_from(total).ok(),
            // Content and semantic search arrive in Phases 2 and 3.
            mode_used: SearchMode::Filename,
            index_incomplete,
        })
    }
}
