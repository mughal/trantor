//! [`RootRepository`] implementation: roots, policies and scan generations.

use crate::clock::ms_to_timestamp;
use crate::codec::{col_u64, enum_str, from_json, parse_enum, to_json, u64_col};
use crate::paths::{StoredPath, key_is_within, restore};
use crate::store::Store;
use crate::to_err;
use rusqlite::{Connection, OptionalExtension, params};
use trantor_domain::ports::{RootRepository, ScanSession};
use trantor_domain::{
    ErrorKind, NewRoot, RootId, RootKind, RootPolicy, RootState, ScanRoot, TrantorError,
    TrantorResult,
};

const ROOT_COLUMNS: &str = "id, path, path_raw, display_name, kind, policy_json, state, \
                            scan_generation, last_scan_completed_at";

fn row_to_root(row: &rusqlite::Row<'_>) -> TrantorResult<ScanRoot> {
    let get = |e: rusqlite::Error| to_err(e);
    let path: String = row.get(1).map_err(get)?;
    let raw: Option<Vec<u8>> = row.get(2).map_err(get)?;
    let kind: String = row.get(4).map_err(get)?;
    let policy: String = row.get(5).map_err(get)?;
    let state: String = row.get(6).map_err(get)?;
    let completed: Option<i64> = row.get(8).map_err(get)?;
    Ok(ScanRoot {
        id: RootId(row.get(0).map_err(get)?),
        path: restore(&path, raw.as_deref()),
        display_name: row.get(3).map_err(get)?,
        kind: parse_enum("roots.kind", &kind)?,
        policy: from_json("roots.policy_json", &policy)?,
        state: parse_enum("roots.state", &state)?,
        scan_generation: col_u64(row.get(7).map_err(get)?),
        last_scan_completed_at: completed.and_then(ms_to_timestamp),
    })
}

pub(crate) fn load_root(conn: &Connection, id: RootId) -> TrantorResult<ScanRoot> {
    let mut stmt = conn
        .prepare_cached(&format!("SELECT {ROOT_COLUMNS} FROM roots WHERE id = ?1"))
        .map_err(to_err)?;
    let mut rows = stmt.query([id.0]).map_err(to_err)?;
    match rows.next().map_err(to_err)? {
        Some(row) => row_to_root(row),
        None => Err(root_not_found(id)),
    }
}

pub(crate) fn root_not_found(id: RootId) -> TrantorError {
    TrantorError::new(ErrorKind::NotFound, format!("root {id} not found"))
}

/// Generation bookkeeping of one root.
struct ScanState {
    state: RootState,
    scan_generation: i64,
    last_complete_generation: i64,
    checkpoint: Option<String>,
}

fn scan_state(conn: &Connection, id: RootId) -> TrantorResult<ScanState> {
    conn.query_row(
        "SELECT state, scan_generation, last_complete_generation, last_scan_checkpoint \
         FROM roots WHERE id = ?1",
        [id.0],
        |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()
    .map_err(to_err)?
    .ok_or_else(|| root_not_found(id))
    .and_then(
        |(state, scan_generation, last_complete_generation, checkpoint)| {
            Ok(ScanState {
                state: parse_enum("roots.state", &state)?,
                scan_generation,
                last_complete_generation,
                checkpoint,
            })
        },
    )
}

fn offline_error(id: RootId) -> TrantorError {
    TrantorError::new(
        ErrorKind::Offline,
        format!("root {id} is offline; reconnect the volume before scanning"),
    )
}

impl RootRepository for Store {
    fn add_root(&self, root: NewRoot) -> TrantorResult<ScanRoot> {
        if root.kind == RootKind::Network && !root.policy.allow_network {
            return Err(TrantorError::new(
                ErrorKind::Config,
                "network locations must be enabled explicitly (allow_network) before they can be indexed",
            ));
        }
        if !root.path.is_absolute() {
            return Err(TrantorError::new(
                ErrorKind::InvalidInput,
                format!("root path must be absolute: {}", root.path.display()),
            ));
        }
        let stored = StoredPath::new(&root.path);
        let now = self.now_ms();
        let policy_json = to_json(&root.policy)?;
        let kind = enum_str(&root.kind)?;
        let id = self.write(|tx| {
            {
                let mut stmt = tx
                    .prepare_cached("SELECT path, path_key FROM roots")
                    .map_err(to_err)?;
                let existing = stmt
                    .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                    .map_err(to_err)?;
                for row in existing {
                    let (path, key) = row.map_err(to_err)?;
                    let relation = if key == stored.key {
                        Some("is already")
                    } else if key_is_within(&stored.key, &key) {
                        Some("is inside")
                    } else if key_is_within(&key, &stored.key) {
                        Some("contains")
                    } else {
                        None
                    };
                    if let Some(relation) = relation {
                        return Err(TrantorError::new(
                            ErrorKind::InvalidInput,
                            format!(
                                "{} {relation} the indexed folder {path}; roots may not overlap",
                                stored.display
                            ),
                        ));
                    }
                }
            }
            tx.execute(
                "INSERT INTO roots (path, path_raw, path_key, display_name, kind, volume_guid, \
                 volume_serial, policy_json, created_at, updated_at, last_seen_online_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?9)",
                params![
                    stored.display,
                    stored.raw,
                    stored.key,
                    root.display_name,
                    kind,
                    root.volume.volume_guid,
                    // Bit-cast: serials are opaque identifiers.
                    root.volume.volume_serial.map(|s| s as i64),
                    policy_json,
                    now,
                ],
            )
            .map_err(to_err)?;
            Ok(RootId(tx.last_insert_rowid()))
        })?;
        Ok(ScanRoot::from_new(id, root))
    }

    fn root(&self, id: RootId) -> TrantorResult<ScanRoot> {
        self.read(|conn| load_root(conn, id))
    }

    fn roots(&self) -> TrantorResult<Vec<ScanRoot>> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached(&format!("SELECT {ROOT_COLUMNS} FROM roots ORDER BY id"))
                .map_err(to_err)?;
            let mut rows = stmt.query([]).map_err(to_err)?;
            let mut out = Vec::new();
            while let Some(row) = rows.next().map_err(to_err)? {
                out.push(row_to_root(row)?);
            }
            Ok(out)
        })
    }

    fn update_policy(&self, id: RootId, policy: &RootPolicy) -> TrantorResult<()> {
        let json = to_json(policy)?;
        let now = self.now_ms();
        self.write(|tx| {
            let n = tx
                .execute(
                    "UPDATE roots SET policy_json = ?2, updated_at = ?3 WHERE id = ?1",
                    params![id.0, json, now],
                )
                .map_err(to_err)?;
            if n == 0 {
                Err(root_not_found(id))
            } else {
                Ok(())
            }
        })
    }

    fn set_root_state(&self, id: RootId, state: RootState) -> TrantorResult<()> {
        let s = enum_str(&state)?;
        let online = !matches!(state, RootState::Offline | RootState::Inaccessible);
        let now = self.now_ms();
        self.write(|tx| {
            let n = tx
                .execute(
                    "UPDATE roots SET state = ?2, updated_at = ?3, \
                     last_seen_online_at = CASE WHEN ?4 THEN ?3 ELSE last_seen_online_at END \
                     WHERE id = ?1",
                    params![id.0, s, now, online],
                )
                .map_err(to_err)?;
            if n == 0 {
                Err(root_not_found(id))
            } else {
                Ok(())
            }
        })
    }

    fn forget_root(&self, id: RootId) -> TrantorResult<()> {
        self.write(|tx| {
            let n = tx
                .execute("DELETE FROM roots WHERE id = ?1", [id.0])
                .map_err(to_err)?;
            if n == 0 {
                Err(root_not_found(id))
            } else {
                Ok(())
            }
        })
    }

    fn begin_scan(&self, id: RootId) -> TrantorResult<ScanSession> {
        let now = self.now_ms();
        self.write(|tx| {
            let s = scan_state(tx, id)?;
            if s.state == RootState::Offline {
                return Err(offline_error(id));
            }
            let resumed = s.last_complete_generation < s.scan_generation;
            let (generation, checkpoint) = if resumed {
                (s.scan_generation, s.checkpoint)
            } else {
                (s.scan_generation + 1, None)
            };
            tx.execute(
                "UPDATE roots SET state = 'scanning', scan_generation = ?2, \
                 last_scan_checkpoint = ?3, updated_at = ?4, last_seen_online_at = ?4 \
                 WHERE id = ?1",
                params![id.0, generation, checkpoint, now],
            )
            .map_err(to_err)?;
            Ok(ScanSession {
                root_id: id,
                generation: col_u64(generation),
                resumed,
                checkpoint,
            })
        })
    }

    fn save_scan_checkpoint(
        &self,
        id: RootId,
        generation: u64,
        checkpoint: &str,
    ) -> TrantorResult<()> {
        let generation = u64_col(generation)?;
        let now = self.now_ms();
        self.write(|tx| {
            let s = scan_state(tx, id)?;
            check_open_generation(id, &s, generation)?;
            tx.execute(
                "UPDATE roots SET last_scan_checkpoint = ?2, updated_at = ?3 WHERE id = ?1",
                params![id.0, checkpoint, now],
            )
            .map_err(to_err)?;
            Ok(())
        })
    }

    fn complete_scan(&self, id: RootId, generation: u64) -> TrantorResult<u64> {
        let generation = u64_col(generation)?;
        let now = self.now_ms();
        self.write(|tx| {
            let s = scan_state(tx, id)?;
            if s.state == RootState::Offline {
                // A walk cannot have completed on a disconnected volume; never
                // turn "offline" into mass "missing" (ADR-0007 §6).
                return Err(offline_error(id));
            }
            check_open_generation(id, &s, generation)?;
            // Excluded rows stay excluded: the walker prunes excluded folders,
            // so not seeing them says nothing, and "missing" would make them
            // visible again via include_non_present.
            let missing = tx
                .execute(
                    "UPDATE files SET state = 'missing', updated_at = ?3 \
                     WHERE root_id = ?1 AND last_seen_generation < ?2 \
                     AND state IN ('present', 'unreadable')",
                    params![id.0, generation, now],
                )
                .map_err(to_err)?;
            tx.execute(
                "UPDATE roots SET state = 'idle', last_complete_generation = ?2, \
                 last_scan_checkpoint = NULL, last_scan_completed_at = ?3, updated_at = ?3 \
                 WHERE id = ?1",
                params![id.0, generation, now],
            )
            .map_err(to_err)?;
            Ok(missing as u64)
        })
    }
}

/// `generation` must be the root's current, not yet completed scan.
fn check_open_generation(id: RootId, s: &ScanState, generation: i64) -> TrantorResult<()> {
    if generation == s.scan_generation && s.last_complete_generation < generation {
        Ok(())
    } else {
        Err(TrantorError::new(
            ErrorKind::InvalidInput,
            format!(
                "scan generation {generation} of root {id} is not open \
                 (current {}, last completed {})",
                s.scan_generation, s.last_complete_generation
            ),
        ))
    }
}
