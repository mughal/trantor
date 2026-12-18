//! SQLite persistence for Trantor.
//!
//! This crate is the **only** place the database schema is defined
//! (`SPEC.md` §4 boundary rules, ADR-0002). It provides:
//!
//! - [`Store`]: the index database (one writer, a pool of readers, WAL).
//! - Implementations of the `trantor-domain` repository ports on `Store`:
//!   [`RootRepository`], [`FileRepository`], [`JobQueue`] and
//!   [`SearchRepository`] (filename/path search), plus [`ScanSink`], the
//!   [`DiscoverySink`] a scanner writes into.
//! - Versioned, embedded migrations ([`migrations`]).

mod browse;
pub mod clock;
mod codec;
mod content;
mod dupes;
mod files;
pub mod jobs;
mod kinds;
pub mod migrations;
pub mod paths;
mod roots;
mod search;
mod store;
mod summaries;
mod text_match;
pub use text_match::TextOptions;
mod vectors;

pub use browse::{ListFilter, ListOrder};
pub use clock::{Clock, ManualClock};
pub use content::{ContentCounts, ContentInfo, ContentMeta, ExtractOutcome, NewExtraction};
pub use dupes::{DuplicatePage, DuplicateRow, HASHABLE_SKIP_REASONS, HashCoverage, HashScope};
pub use files::{ScanSink, ScanTotals};
pub use kinds::{KindCheck, KindCounts, KindSource, TYPE_KEY_SQL};
pub use search::{HitSource, LiteralResults};
pub use store::{Store, StoreOptions};
pub use summaries::{ChunkMatch, StoredSummary, SummaryCounts, SummaryOutcome, SummaryScope};
pub use trantor_domain::ports::{
    DiscoverySink, FileRepository, JobQueue, RootRepository, SearchRepository,
};
pub use vectors::{EmbeddingCounts, NamespaceId, SemanticHit, vectors_available};

use rusqlite::Connection;
use std::path::Path;
use std::time::Duration;
use trantor_domain::{TrantorError, TrantorResult};

pub use migrations::{MIGRATIONS, Migration, current_version, latest_version, migrate};

/// Busy timeout applied to every connection.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Open (creating if needed) the database at `path`, apply connection
/// pragmas and run pending migrations.
pub fn open(path: &Path) -> TrantorResult<Connection> {
    vectors::register();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut conn = Connection::open(path).map_err(to_err)?;
    configure(&conn, true)?;
    migrate(&mut conn)?;
    Ok(conn)
}

/// Open a migrated in-memory database (tests, `doctor` self-check).
pub fn open_in_memory() -> TrantorResult<Connection> {
    vectors::register();
    let mut conn = Connection::open_in_memory().map_err(to_err)?;
    configure(&conn, false)?;
    migrate(&mut conn)?;
    Ok(conn)
}

pub(crate) fn configure(conn: &Connection, wal: bool) -> TrantorResult<()> {
    conn.busy_timeout(BUSY_TIMEOUT).map_err(to_err)?;
    conn.pragma_update(None, "foreign_keys", "ON")
        .map_err(to_err)?;
    conn.pragma_update(None, "temp_store", "MEMORY")
        .map_err(to_err)?;
    conn.pragma_update(None, "cache_size", -65_536)
        .map_err(to_err)?;
    if wal {
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(to_err)?;
        conn.pragma_update(None, "synchronous", "NORMAL")
            .map_err(to_err)?;
    }
    Ok(())
}

/// Version string of the linked SQLite library.
#[must_use]
pub fn sqlite_version() -> &'static str {
    rusqlite::version()
}

/// Whether the linked SQLite was compiled with FTS5 (required from Phase 2).
pub fn fts5_available(conn: &Connection) -> TrantorResult<bool> {
    let n: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_compile_options WHERE compile_options = 'ENABLE_FTS5'",
            [],
            |r| r.get(0),
        )
        .map_err(to_err)?;
    Ok(n > 0)
}

/// Run SQLite's integrity check; `Ok(())` when the database reports "ok".
pub fn integrity_check(conn: &Connection) -> TrantorResult<()> {
    let result: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .map_err(to_err)?;
    if result == "ok" {
        Ok(())
    } else {
        Err(TrantorError::storage(format!("integrity_check: {result}")))
    }
}

/// Implementation status reported by `trantor doctor`: Phase 1 schema and
/// repositories are implemented.
pub const STATUS: trantor_domain::ports::CrateStatus = trantor_domain::ports::CrateStatus {
    name: env!("CARGO_PKG_NAME"),
    phase: 1,
    implemented: true,
};

pub(crate) fn to_err(e: rusqlite::Error) -> TrantorError {
    TrantorError::storage(e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_db_is_migrated_and_healthy() {
        let conn = open_in_memory().expect("open");
        assert_eq!(current_version(&conn).expect("version"), latest_version());
        integrity_check(&conn).expect("integrity");
        let fk: i64 = conn
            .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
            .expect("pragma");
        assert_eq!(fk, 1);
    }

    #[test]
    fn bundled_sqlite_has_fts5() {
        let conn = open_in_memory().expect("open");
        assert!(fts5_available(&conn).expect("query"));
    }

    #[test]
    fn file_db_uses_wal_and_reopens_idempotently() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("trantor.sqlite3");
        {
            let conn = open(&path).expect("first open");
            let mode: String = conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .expect("pragma");
            assert_eq!(mode.to_lowercase(), "wal");
        }
        let conn = open(&path).expect("reopen");
        assert_eq!(current_version(&conn).expect("version"), latest_version());
    }
}
