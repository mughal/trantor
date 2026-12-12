//! Browsing the index without a text query (Phase 1 desktop dashboard):
//! file counts by extension and paged listings by extension set.
//!
//! The same visibility rule as search applies: only present or unreadable
//! files of online roots, never excluded, missing or offline ones.

use crate::files::{FILE_COLUMNS, row_to_file};
use crate::kinds::TYPE_KEY_SQL;
use crate::store::Store;
use crate::to_err;
use rusqlite::types::Value;
use trantor_domain::{FileRecord, RootId, TrantorResult};

const VISIBLE: &str = "f.state IN ('present', 'unreadable') AND r.state <> 'offline'";

/// Which files a [`Store::list_files`] call returns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListFilter {
    /// Restrict to one root.
    pub root: Option<RootId>,
    /// Only these extensions (lowercase, no dot). `None` = any.
    pub extensions: Option<Vec<String>>,
    /// Never these extensions; files without an extension count as not
    /// listed here. Used for the "Others" bucket.
    pub exclude_extensions: Vec<String>,
}

/// Sort order for listings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ListOrder {
    /// Newest modification first.
    #[default]
    Recent,
    Name,
    Largest,
}

pub(crate) fn where_clause(filter: &ListFilter) -> (String, Vec<Value>) {
    let mut conds = vec![VISIBLE.to_owned()];
    let mut params = Vec::new();
    if let Some(r) = filter.root {
        conds.push("f.root_id = ?".into());
        params.push(Value::Integer(r.0));
    }
    if let Some(exts) = &filter.extensions {
        if exts.is_empty() {
            conds.push("0".into());
        } else {
            conds.push(format!(
                "{TYPE_KEY_SQL} IN ({})",
                vec!["?"; exts.len()].join(", ")
            ));
            params.extend(exts.iter().map(|e| Value::Text(e.to_lowercase())));
        }
    }
    if !filter.exclude_extensions.is_empty() {
        conds.push(format!(
            "({TYPE_KEY_SQL} IS NULL OR {TYPE_KEY_SQL} NOT IN ({}))",
            vec!["?"; filter.exclude_extensions.len()].join(", ")
        ));
        params.extend(
            filter
                .exclude_extensions
                .iter()
                .map(|e| Value::Text(e.to_lowercase())),
        );
    }
    (conds.join(" AND "), params)
}

impl Store {
    /// Visible file count per extension (`None` = no extension), optionally
    /// for one root. Largest first.
    pub fn extension_counts(
        &self,
        root: Option<RootId>,
    ) -> TrantorResult<Vec<(Option<String>, u64)>> {
        let filter = ListFilter {
            root,
            ..ListFilter::default()
        };
        let (where_sql, params) = where_clause(&filter);
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached(&format!(
                    "SELECT {TYPE_KEY_SQL} AS t, COUNT(*) AS n FROM files f \
                     JOIN roots r ON r.id = f.root_id \
                     WHERE {where_sql} GROUP BY t ORDER BY n DESC, t"
                ))
                .map_err(to_err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params.iter()), |r| {
                    Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?))
                })
                .map_err(to_err)?;
            rows.map(|row| {
                row.map(|(e, n)| (e, u64::try_from(n).unwrap_or(0)))
                    .map_err(to_err)
            })
            .collect()
        })
    }

    /// One page of visible files matching `filter`, plus the total count.
    pub fn list_files(
        &self,
        filter: &ListFilter,
        order: ListOrder,
        offset: u32,
        limit: u32,
    ) -> TrantorResult<(Vec<FileRecord>, u64)> {
        let (where_sql, params) = where_clause(filter);
        let order_sql = match order {
            ListOrder::Recent => "f.mtime_ns IS NULL, f.mtime_ns DESC, f.id",
            ListOrder::Name => "f.name_key, f.rel_key, f.id",
            ListOrder::Largest => "f.size DESC, f.id",
        };
        self.read(|conn| {
            let mut page_params = params.clone();
            page_params.push(Value::Integer(i64::from(limit)));
            page_params.push(Value::Integer(i64::from(offset)));
            let mut stmt = conn
                .prepare_cached(&format!(
                    "SELECT {FILE_COLUMNS} FROM files f JOIN roots r ON r.id = f.root_id \
                     WHERE {where_sql} ORDER BY {order_sql} LIMIT ? OFFSET ?"
                ))
                .map_err(to_err)?;
            let mut rows = stmt
                .query(rusqlite::params_from_iter(page_params.iter()))
                .map_err(to_err)?;
            let mut files = Vec::new();
            while let Some(row) = rows.next().map_err(to_err)? {
                files.push(row_to_file(row)?);
            }
            let total: i64 = conn
                .prepare_cached(&format!(
                    "SELECT COUNT(*) FROM files f JOIN roots r ON r.id = f.root_id WHERE {where_sql}"
                ))
                .map_err(to_err)?
                .query_row(rusqlite::params_from_iter(params.iter()), |r| r.get(0))
                .map_err(to_err)?;
            Ok((files, u64::try_from(total).unwrap_or(0)))
        })
    }
}
