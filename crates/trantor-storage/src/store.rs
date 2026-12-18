//! The [`Store`]: one write connection and a small pool of read connections
//! over the index database (ADR-0002 §2).
//!
//! Writes are serialised through a single connection and run in
//! `BEGIN IMMEDIATE` transactions, one per repository call (a discovery batch
//! is one transaction). Readers use separate `query_only` connections so WAL
//! lets searches run while the writer commits. Feature crates use the
//! repository traits implemented on `Store`; they never see SQL.

use crate::clock::Clock;
use crate::{configure, migrations, to_err};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use trantor_domain::{TrantorError, TrantorResult};

/// Options for [`Store::open_with`].
#[derive(Debug, Clone)]
pub struct StoreOptions {
    /// Number of read-only connections (ADR-0002 default: 4). Zero routes
    /// reads through the writer connection.
    pub readers: usize,
    pub clock: Clock,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            readers: 4,
            clock: Clock::system(),
        }
    }
}

/// Handle to the index database. Cheap to share behind an `Arc`.
pub struct Store {
    writer: Mutex<Connection>,
    readers: Vec<Mutex<Connection>>,
    next_reader: AtomicUsize,
    pub(crate) clock: Clock,
    path: Option<PathBuf>,
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Store")
            .field("path", &self.path)
            .field("readers", &self.readers.len())
            .finish_non_exhaustive()
    }
}

impl Store {
    /// Open (creating and migrating if needed) the database at `path`.
    pub fn open(path: &Path) -> TrantorResult<Self> {
        Self::open_with(path, StoreOptions::default())
    }

    pub fn open_with(path: &Path, options: StoreOptions) -> TrantorResult<Self> {
        let writer = crate::open(path)?;
        quick_check(&writer)?;
        crate::text_match::register(&writer)?;
        let readers = (0..options.readers)
            .map(|_| open_reader(path).map(Mutex::new))
            .collect::<TrantorResult<Vec<_>>>()?;
        Ok(Self {
            writer: Mutex::new(writer),
            readers,
            next_reader: AtomicUsize::new(0),
            clock: options.clock,
            path: Some(path.to_owned()),
        })
    }

    /// A migrated in-memory store (tests). Reads share the writer connection.
    pub fn open_in_memory() -> TrantorResult<Self> {
        Self::open_in_memory_with_clock(Clock::system())
    }

    pub fn open_in_memory_with_clock(clock: Clock) -> TrantorResult<Self> {
        let writer = crate::open_in_memory()?;
        crate::text_match::register(&writer)?;
        Ok(Self {
            writer: Mutex::new(writer),
            readers: Vec::new(),
            next_reader: AtomicUsize::new(0),
            clock,
            path: None,
        })
    }

    /// Database file, if not in memory.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Schema version of the open database.
    pub fn schema_version(&self) -> TrantorResult<u32> {
        self.read(migrations::current_version)
    }

    /// Full `PRAGMA integrity_check` plus a foreign-key check (for
    /// `trantor doctor`; startup only runs `quick_check`).
    pub fn integrity_check(&self) -> TrantorResult<()> {
        let conn = lock(&self.writer)?;
        crate::integrity_check(&conn)?;
        let fk_violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .map_err(to_err)?;
        if fk_violations > 0 {
            return Err(TrantorError::storage(format!(
                "foreign_key_check: {fk_violations} violation(s)"
            )));
        }
        // The filename index must match the files table.
        conn.execute(
            "INSERT INTO files_name_fts (files_name_fts) VALUES ('integrity-check')",
            [],
        )
        .map_err(|e| TrantorError::storage(format!("filename index: {e}")))?;
        Ok(())
    }

    /// Truncate the WAL file; call when idle (ADR-0002 §1).
    pub fn checkpoint(&self) -> TrantorResult<()> {
        let conn = lock(&self.writer)?;
        conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
            .map_err(to_err)
    }

    pub(crate) fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    /// Run `f` in an immediate write transaction; commit on `Ok`, roll back
    /// on `Err`.
    pub(crate) fn write<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> TrantorResult<T>,
    ) -> TrantorResult<T> {
        let mut conn = lock(&self.writer)?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(to_err)?;
        let value = f(&tx)?;
        tx.commit().map_err(to_err)?;
        Ok(value)
    }

    /// Run `f` on a read connection.
    pub(crate) fn read<T>(
        &self,
        f: impl FnOnce(&Connection) -> TrantorResult<T>,
    ) -> TrantorResult<T> {
        if self.readers.is_empty() {
            let conn = lock(&self.writer)?;
            return f(&conn);
        }
        let start = self.next_reader.fetch_add(1, Ordering::Relaxed);
        let n = self.readers.len();
        for i in 0..n {
            if let Ok(conn) = self.readers[(start + i) % n].try_lock() {
                return f(&conn);
            }
        }
        let conn = lock(&self.readers[start % n])?;
        f(&conn)
    }
}

fn lock(m: &Mutex<Connection>) -> TrantorResult<MutexGuard<'_, Connection>> {
    m.lock()
        .map_err(|_| TrantorError::internal("database connection mutex poisoned"))
}

fn open_reader(path: &Path) -> TrantorResult<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(to_err)?;
    configure(&conn, false)?;
    crate::text_match::register(&conn)?;
    conn.pragma_update(None, "query_only", "ON")
        .map_err(to_err)?;
    Ok(conn)
}

/// Fast startup corruption check (ADR-0002 §1).
fn quick_check(conn: &Connection) -> TrantorResult<()> {
    let result: String = conn
        .query_row("PRAGMA quick_check", [], |r| r.get(0))
        .map_err(to_err)?;
    if result == "ok" {
        Ok(())
    } else {
        Err(TrantorError::storage(format!(
            "index database failed quick_check ({result}); rebuild the index"
        )))
    }
}
