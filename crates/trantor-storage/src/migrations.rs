//! Versioned, forward-only migrations tracked with `PRAGMA user_version`.
//!
//! Each migration runs in its own transaction; a failure rolls back that step
//! and leaves the database at the previous version. Opening a database newer
//! than this binary understands is refused rather than risking corruption.

use crate::to_err;
use rusqlite::Connection;
use trantor_domain::{ErrorKind, TrantorError, TrantorResult};

/// One schema migration.
#[derive(Debug, Clone, Copy)]
pub struct Migration {
    /// Target `user_version` after this migration (1-based, contiguous).
    pub version: u32,
    pub name: &'static str,
    pub sql: &'static str,
}

/// All migrations, in order. Append only; never edit a merged migration.
pub const MIGRATIONS: &[Migration] = &[Migration {
    version: 1,
    name: "0001_placeholder",
    sql: include_str!("../migrations/0001_placeholder.sql"),
}];

/// Highest schema version this build knows.
#[must_use]
pub fn latest_version() -> u32 {
    MIGRATIONS.last().map_or(0, |m| m.version)
}

/// Schema version recorded in the database.
pub fn current_version(conn: &Connection) -> TrantorResult<u32> {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(to_err)
}

/// Apply all pending migrations. Returns the number applied.
pub fn migrate(conn: &mut Connection) -> TrantorResult<usize> {
    apply(conn, MIGRATIONS)
}

pub(crate) fn apply(conn: &mut Connection, migrations: &[Migration]) -> TrantorResult<usize> {
    let current = current_version(conn)?;
    let latest = migrations.last().map_or(0, |m| m.version);
    if current > latest {
        return Err(TrantorError::new(
            ErrorKind::Storage,
            format!(
                "database schema v{current} is newer than this build (v{latest}); \
                 upgrade Trantor or rebuild the index"
            ),
        ));
    }
    let mut applied = 0;
    for m in migrations.iter().filter(|m| m.version > current) {
        let tx = conn.transaction().map_err(to_err)?;
        tx.execute_batch(m.sql)
            .map_err(|e| TrantorError::storage(format!("migration {} failed: {e}", m.name)))?;
        tx.pragma_update(None, "user_version", m.version)
            .map_err(to_err)?;
        tx.commit().map_err(to_err)?;
        applied += 1;
    }
    Ok(applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_are_contiguous_from_one() {
        for (i, m) in MIGRATIONS.iter().enumerate() {
            assert_eq!(m.version as usize, i + 1, "{} out of order", m.name);
        }
    }

    #[test]
    fn migrate_is_idempotent() {
        let mut conn = Connection::open_in_memory().expect("open");
        assert_eq!(migrate(&mut conn).expect("first"), MIGRATIONS.len());
        assert_eq!(migrate(&mut conn).expect("second"), 0);
        assert_eq!(current_version(&conn).expect("v"), latest_version());
    }

    #[test]
    fn newer_database_is_refused() {
        let mut conn = Connection::open_in_memory().expect("open");
        conn.pragma_update(None, "user_version", latest_version() + 1)
            .expect("set");
        let err = migrate(&mut conn).expect_err("must refuse");
        assert_eq!(err.kind, ErrorKind::Storage);
    }

    #[test]
    fn failed_migration_rolls_back() {
        let bad = [
            Migration {
                version: 1,
                name: "ok",
                sql: "CREATE TABLE a(x INTEGER);",
            },
            Migration {
                version: 2,
                name: "bad",
                sql: "CREATE TABLE b(x INTEGER); NOT SQL;",
            },
        ];
        let mut conn = Connection::open_in_memory().expect("open");
        assert!(apply(&mut conn, &bad).is_err());
        assert_eq!(current_version(&conn).expect("v"), 1);
        let b_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'b'",
                [],
                |r| r.get(0),
            )
            .expect("query");
        assert_eq!(b_exists, 0, "partial migration must roll back");
    }
}
