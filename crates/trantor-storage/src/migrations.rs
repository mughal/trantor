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
pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "0001_placeholder",
        sql: include_str!("../migrations/0001_placeholder.sql"),
    },
    Migration {
        version: 2,
        name: "0002_core_index",
        sql: include_str!("../migrations/0002_core_index.sql"),
    },
    Migration {
        version: 3,
        name: "0003_content_index",
        sql: include_str!("../migrations/0003_content_index.sql"),
    },
    Migration {
        version: 4,
        name: "0004_duplicates",
        sql: include_str!("../migrations/0004_duplicates.sql"),
    },
    Migration {
        version: 5,
        name: "0005_vectors_and_settings",
        sql: include_str!("../migrations/0005_vectors_and_settings.sql"),
    },
    Migration {
        version: 6,
        name: "0006_summaries",
        sql: include_str!("../migrations/0006_summaries.sql"),
    },
    Migration {
        version: 7,
        name: "0007_file_kinds",
        sql: include_str!("../migrations/0007_file_kinds.sql"),
    },
];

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
    let mut applied: Vec<&Migration> = Vec::new();
    for m in migrations.iter().filter(|m| m.version > current) {
        let tx = conn.transaction().map_err(to_err)?;
        tx.execute_batch(m.sql)
            .map_err(|e| TrantorError::storage(format!("migration {} failed: {e}", m.name)))?;
        applied.push(m);
        record_applied(&tx, &applied)?;
        tx.pragma_update(None, "user_version", m.version)
            .map_err(to_err)?;
        tx.commit().map_err(to_err)?;
    }
    Ok(applied.len())
}

/// Record migrations applied in this run in `schema_migrations`, once that
/// table exists (it is created by migration 2).
fn record_applied(conn: &Connection, applied: &[&Migration]) -> TrantorResult<()> {
    let exists: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations')",
            [],
            |r| r.get(0),
        )
        .map_err(to_err)?;
    if !exists {
        return Ok(());
    }
    let now = crate::clock::system_now_ms();
    for m in applied {
        conn.execute(
            "INSERT OR REPLACE INTO schema_migrations (version, name, applied_at, app_version) \
             VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![m.version, m.name, now, env!("CARGO_PKG_VERSION")],
        )
        .map_err(to_err)?;
    }
    Ok(())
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
    fn applied_migrations_are_recorded() {
        let mut conn = Connection::open_in_memory().expect("open");
        migrate(&mut conn).expect("migrate");
        let rows: Vec<(u32, String, i64)> = conn
            .prepare("SELECT version, name, applied_at FROM schema_migrations ORDER BY version")
            .expect("prepare")
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        assert_eq!(rows.len(), MIGRATIONS.len());
        for (row, m) in rows.iter().zip(MIGRATIONS) {
            assert_eq!((row.0, row.1.as_str()), (m.version, m.name));
            assert!(row.2 > 0, "{} has no timestamp", m.name);
        }
    }

    #[test]
    fn upgrade_from_v1_keeps_settings() {
        let mut conn = Connection::open_in_memory().expect("open");
        apply(&mut conn, &MIGRATIONS[..1]).expect("v1");
        conn.execute(
            "INSERT INTO settings (key, value_json, updated_at) VALUES ('theme', '\"dark\"', 'x')",
            [],
        )
        .expect("seed");
        assert_eq!(migrate(&mut conn).expect("upgrade"), MIGRATIONS.len() - 1);
        let v: String = conn
            .query_row(
                "SELECT value_json FROM settings WHERE key = 'theme'",
                [],
                |r| r.get(0),
            )
            .expect("setting kept");
        assert_eq!(v, "\"dark\"");
        let fk_errors: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .expect("fk check");
        assert_eq!(fk_errors, 0);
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
