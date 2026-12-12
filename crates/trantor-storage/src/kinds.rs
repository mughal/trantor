//! File types recognised from content (migration 0007). The work list is
//! every present file whose `kind_checked` is below the current check
//! version; the result is stored on the `files` row.

use crate::store::Store;
use crate::to_err;
use rusqlite::params;
use std::path::PathBuf;
use trantor_domain::{FileId, TrantorResult};

/// SQL for a file's type key: what its content revealed, else its
/// extension. Every file-type filter and count uses this.
pub const TYPE_KEY_SQL: &str = "coalesce(f.kind, f.ext)";

/// How a file's type was recognised.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindSource {
    /// Its first bytes (a fixed signature such as "MZ" for programs).
    Signature,
    /// The optional Magika model.
    Magika,
}

impl KindSource {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Signature => "signature",
            Self::Magika => "magika",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "signature" => Some(Self::Signature),
            "magika" => Some(Self::Magika),
            _ => None,
        }
    }
}

/// A file waiting to have its type checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KindCheck {
    pub file_id: FileId,
    pub path: PathBuf,
    /// Lowercase extension, if any.
    pub ext: Option<String>,
    pub size: u64,
    /// Size and modification time when listed; the result is stored only
    /// if the file still has them.
    pub(crate) mtime_ns: Option<i64>,
}

/// Progress of type checks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KindCounts {
    /// Files checked at the current version.
    pub checked: u64,
    /// Files still to check.
    pub pending: u64,
    /// Files whose content showed another type than their extension.
    pub by_signature: u64,
    pub by_magika: u64,
}

impl Store {
    /// Up to `limit` present files not yet checked at `version`.
    pub fn pending_kind_checks(&self, version: i64, limit: u32) -> TrantorResult<Vec<KindCheck>> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached(
                    "SELECT f.id, f.display_path, f.ext, f.size, f.mtime_ns FROM files f \
                     JOIN roots r ON r.id = f.root_id \
                     WHERE f.kind_checked < ?1 AND f.state = 'present' \
                     AND r.state <> 'offline' ORDER BY f.id LIMIT ?2",
                )
                .map_err(to_err)?;
            let rows = stmt
                .query_map(params![version, i64::from(limit)], |r| {
                    Ok(KindCheck {
                        file_id: FileId(r.get(0)?),
                        path: PathBuf::from(r.get::<_, String>(1)?),
                        ext: r.get(2)?,
                        size: u64::try_from(r.get::<_, i64>(3)?).unwrap_or(0),
                        mtime_ns: r.get(4)?,
                    })
                })
                .map_err(to_err)?;
            rows.map(|r| r.map_err(to_err)).collect()
        })
    }

    /// Store check results: `kind` is `None` when the extension is right.
    /// Skipped for files that changed since they were listed.
    pub fn set_kinds(
        &self,
        results: &[(KindCheck, Option<(String, KindSource)>)],
        version: i64,
    ) -> TrantorResult<()> {
        self.write(|tx| {
            let mut stmt = tx
                .prepare_cached(
                    "UPDATE files SET kind = ?1, kind_source = ?2, kind_checked = ?3 \
                     WHERE id = ?4 AND size = ?5 AND mtime_ns IS ?6",
                )
                .map_err(to_err)?;
            for (c, found) in results {
                let (kind, source) = match found {
                    Some((k, s)) => (Some(k.to_lowercase()), Some(s.as_str())),
                    None => (None, None),
                };
                stmt.execute(params![
                    kind,
                    source,
                    version,
                    c.file_id.0,
                    i64::try_from(c.size).unwrap_or(i64::MAX),
                    c.mtime_ns
                ])
                .map_err(to_err)?;
            }
            Ok(())
        })
    }

    /// Checked and pending files at `version`, and how many were
    /// recognised as another type than their extension says.
    pub fn kind_counts(&self, version: i64) -> TrantorResult<KindCounts> {
        self.read(|conn| {
            conn.query_row(
                "SELECT coalesce(sum(f.kind_checked >= ?1), 0), \
                        coalesce(sum(f.kind_checked < ?1), 0), \
                        coalesce(sum(f.kind_source = 'signature'), 0), \
                        coalesce(sum(f.kind_source = 'magika'), 0) \
                 FROM files f JOIN roots r ON r.id = f.root_id \
                 WHERE f.state = 'present' AND r.state <> 'offline'",
                params![version],
                |r| {
                    let n = |i| r.get::<_, i64>(i).map(|v| u64::try_from(v).unwrap_or(0));
                    Ok(KindCounts {
                        checked: n(0)?,
                        pending: n(1)?,
                        by_signature: n(2)?,
                        by_magika: n(3)?,
                    })
                },
            )
            .map_err(to_err)
        })
    }

    /// Check every file's type again (Reindex). Results stay in use until
    /// each file is checked again. Returns how many files were reset.
    pub fn reset_kind_checks(&self) -> TrantorResult<u64> {
        self.write(|tx| {
            let n = tx
                .execute(
                    "UPDATE files SET kind_checked = 0 WHERE kind_checked <> 0",
                    [],
                )
                .map_err(to_err)?;
            Ok(n as u64)
        })
    }

    /// The type a file's content revealed, if it differs from its
    /// extension.
    pub fn file_kind(&self, id: FileId) -> TrantorResult<Option<(String, KindSource)>> {
        self.read(|conn| {
            let row: Option<(Option<String>, Option<String>)> = conn
                .query_row(
                    "SELECT kind, kind_source FROM files WHERE id = ?1",
                    params![id.0],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .map(Some)
                .or_else(|e| match e {
                    rusqlite::Error::QueryReturnedNoRows => Ok(None),
                    e => Err(e),
                })
                .map_err(to_err)?;
            Ok(row.and_then(|(k, s)| Some((k?, KindSource::parse(&s?)?))))
        })
    }
}
