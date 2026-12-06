//! [`JobQueue`] implementation: durable, deduplicated jobs with leases.
//!
//! Delivery is at-least-once. A worker leases a job for a bounded time and
//! must renew the lease for long work; if it dies, the lease expires and the
//! next `lease` call hands the job out again (or fails it once
//! `max_attempts` is used up). Every ownership-checked call fails with
//! `Busy` when the caller no longer holds the lease.

use crate::clock::{duration_ms, ms_to_timestamp};
use crate::codec::{from_json, parse_enum, to_json};
use crate::store::Store;
use crate::to_err;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::time::Duration;
use trantor_domain::ports::JobQueue;
use trantor_domain::{
    ErrorKind, JobCounts, JobId, JobKind, JobRecord, JobStatus, TrantorError, TrantorResult,
};

/// First retry delay; doubles per attempt.
pub const RETRY_BASE: Duration = Duration::from_secs(5);
/// Upper bound on retry delay.
pub const RETRY_MAX: Duration = Duration::from_secs(60 * 60);

const JOB_COLUMNS: &str =
    "id, kind_json, status, priority, attempts, lease_expires_at, last_error_json, checkpoint_json";

fn row_to_job(r: &rusqlite::Row<'_>) -> TrantorResult<JobRecord> {
    let e = to_err;
    let kind: String = r.get(1).map_err(e)?;
    let status: String = r.get(2).map_err(e)?;
    let lease: Option<i64> = r.get(5).map_err(e)?;
    let error: Option<String> = r.get(6).map_err(e)?;
    Ok(JobRecord {
        id: JobId(r.get(0).map_err(e)?),
        kind: from_json("job_queue.kind_json", &kind)?,
        status: parse_enum("job_queue.status", &status)?,
        priority: r.get(3).map_err(e)?,
        attempts: u32::try_from(r.get::<_, i64>(4).map_err(e)?).unwrap_or(u32::MAX),
        lease_expires_at: lease.and_then(ms_to_timestamp),
        last_error: error
            .map(|s| from_json("job_queue.last_error_json", &s))
            .transpose()?,
        checkpoint: r.get(7).map_err(e)?,
    })
}

fn job_not_found(id: JobId) -> TrantorError {
    TrantorError::new(ErrorKind::NotFound, format!("job {id} not found"))
}

fn load_job(conn: &Connection, id: JobId) -> TrantorResult<JobRecord> {
    let mut stmt = conn
        .prepare_cached(&format!(
            "SELECT {JOB_COLUMNS} FROM job_queue WHERE id = ?1"
        ))
        .map_err(to_err)?;
    let mut rows = stmt.query([id.0]).map_err(to_err)?;
    match rows.next().map_err(to_err)? {
        Some(row) => row_to_job(row),
        None => Err(job_not_found(id)),
    }
}

/// Error for an ownership-checked update that matched no row.
fn lease_lost(conn: &Connection, id: JobId, owner: &str) -> TrantorError {
    match load_job(conn, id) {
        Err(e) => e,
        Ok(job) => TrantorError::new(
            ErrorKind::Busy,
            format!(
                "worker {owner:?} no longer holds the lease on job {id} (status {:?})",
                job.status
            ),
        ),
    }
}

/// Delay before retry number `attempts` (1-based): 5 s, 10 s, 20 s ... ≤ 1 h.
#[must_use]
pub fn retry_delay(attempts: u32) -> Duration {
    let factor = 1u32
        .checked_shl(attempts.saturating_sub(1))
        .unwrap_or(u32::MAX);
    RETRY_BASE.saturating_mul(factor).min(RETRY_MAX)
}

fn kind_tag(kind: &JobKind) -> &'static str {
    match kind {
        JobKind::ScanRoot { .. } => "scan_root",
        JobKind::Reconcile { .. } => "reconcile",
        JobKind::ExtractContent { .. } => "extract_content",
        JobKind::EmbedChunks { .. } => "embed_chunks",
        JobKind::HashFile { .. } => "hash_file",
    }
}

/// Root/file a job belongs to, so it is deleted with them.
fn owners(kind: &JobKind) -> (Option<i64>, Option<i64>) {
    match kind {
        JobKind::ScanRoot { root_id } | JobKind::Reconcile { root_id } => (Some(root_id.0), None),
        JobKind::ExtractContent { file_id, .. }
        | JobKind::EmbedChunks { file_id, .. }
        | JobKind::HashFile { file_id } => (None, Some(file_id.0)),
    }
}

/// Requeue or fail jobs whose lease expired.
fn reclaim_expired(tx: &Transaction<'_>, now: i64) -> TrantorResult<()> {
    let expired = to_json(&TrantorError::new(
        ErrorKind::Internal,
        "worker lease expired too many times",
    ))?;
    tx.prepare_cached(
        "UPDATE job_queue SET \
           status = CASE WHEN attempts >= max_attempts THEN 'failed' ELSE 'queued' END, \
           last_error_json = CASE WHEN attempts >= max_attempts THEN ?2 ELSE last_error_json END, \
           lease_owner = NULL, lease_expires_at = NULL, updated_at = ?1 \
         WHERE status = 'running' AND lease_expires_at <= ?1",
    )
    .map_err(to_err)?
    .execute(params![now, expired])
    .map_err(to_err)?;
    Ok(())
}

impl JobQueue for Store {
    fn enqueue(&self, kind: &JobKind, priority: i32) -> TrantorResult<JobId> {
        let kind_json = to_json(kind)?;
        let dedupe = kind.dedupe_key();
        let (root_id, file_id) = owners(kind);
        let now = self.now_ms();
        self.write(|tx| {
            tx.prepare_cached(
                "INSERT INTO job_queue (kind, kind_json, dedupe_key, root_id, file_id, priority, \
                   run_after, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?7) \
                 ON CONFLICT (dedupe_key) DO UPDATE SET \
                   priority = max(priority, excluded.priority), \
                   rerun = CASE WHEN status = 'running' THEN 1 ELSE rerun END, \
                   attempts = CASE WHEN status IN ('succeeded', 'failed', 'cancelled') THEN 0 ELSE attempts END, \
                   last_error_json = CASE WHEN status IN ('succeeded', 'failed', 'cancelled') THEN NULL ELSE last_error_json END, \
                   checkpoint_json = CASE WHEN status IN ('succeeded', 'failed', 'cancelled') THEN NULL ELSE checkpoint_json END, \
                   run_after = CASE WHEN status IN ('succeeded', 'failed', 'cancelled') THEN excluded.run_after ELSE run_after END, \
                   status = CASE WHEN status IN ('succeeded', 'failed', 'cancelled') THEN 'queued' ELSE status END, \
                   updated_at = excluded.updated_at \
                 RETURNING id",
            )
            .map_err(to_err)?
            .query_row(
                params![kind_tag(kind), kind_json, dedupe, root_id, file_id, priority, now],
                |r| r.get(0),
            )
            .map(JobId)
            .map_err(|e| match e.sqlite_error_code() {
                Some(rusqlite::ErrorCode::ConstraintViolation) => TrantorError::new(
                    ErrorKind::NotFound,
                    format!("cannot queue {dedupe}: its root or file does not exist"),
                ),
                _ => to_err(e),
            })
        })
    }

    fn lease(&self, owner: &str, lease_for: Duration) -> TrantorResult<Option<JobRecord>> {
        let now = self.now_ms();
        let expires = now.saturating_add(duration_ms(lease_for));
        self.write(|tx| {
            reclaim_expired(tx, now)?;
            let mut stmt = tx
                .prepare_cached(&format!(
                    "UPDATE job_queue SET status = 'running', lease_owner = ?1, \
                       lease_expires_at = ?2, attempts = attempts + 1, updated_at = ?3 \
                     WHERE id = (SELECT id FROM job_queue \
                                 WHERE status = 'queued' AND run_after <= ?3 \
                                 ORDER BY priority DESC, id LIMIT 1) \
                     RETURNING {JOB_COLUMNS}"
                ))
                .map_err(to_err)?;
            let mut rows = stmt.query(params![owner, expires, now]).map_err(to_err)?;
            rows.next().map_err(to_err)?.map(row_to_job).transpose()
        })
    }

    fn renew_lease(&self, id: JobId, owner: &str, lease_for: Duration) -> TrantorResult<()> {
        let now = self.now_ms();
        let expires = now.saturating_add(duration_ms(lease_for));
        self.write(|tx| {
            let n = tx
                .execute(
                    "UPDATE job_queue SET lease_expires_at = ?3, updated_at = ?4 \
                     WHERE id = ?1 AND status = 'running' AND lease_owner = ?2",
                    params![id.0, owner, expires, now],
                )
                .map_err(to_err)?;
            if n == 0 {
                Err(lease_lost(tx, id, owner))
            } else {
                Ok(())
            }
        })
    }

    fn save_job_checkpoint(&self, id: JobId, owner: &str, checkpoint: &str) -> TrantorResult<()> {
        let now = self.now_ms();
        self.write(|tx| {
            let n = tx
                .execute(
                    "UPDATE job_queue SET checkpoint_json = ?3, updated_at = ?4 \
                     WHERE id = ?1 AND status = 'running' AND lease_owner = ?2",
                    params![id.0, owner, checkpoint, now],
                )
                .map_err(to_err)?;
            if n == 0 {
                Err(lease_lost(tx, id, owner))
            } else {
                Ok(())
            }
        })
    }

    fn complete(&self, id: JobId, owner: &str) -> TrantorResult<()> {
        let now = self.now_ms();
        self.write(|tx| {
            let n = tx
                .execute(
                    "UPDATE job_queue SET \
                       status = CASE WHEN rerun = 1 THEN 'queued' ELSE 'succeeded' END, \
                       attempts = CASE WHEN rerun = 1 THEN 0 ELSE attempts END, \
                       checkpoint_json = NULL, rerun = 0, run_after = ?3, \
                       lease_owner = NULL, lease_expires_at = NULL, last_error_json = NULL, \
                       updated_at = ?3 \
                     WHERE id = ?1 AND status = 'running' AND lease_owner = ?2",
                    params![id.0, owner, now],
                )
                .map_err(to_err)?;
            if n == 0 {
                Err(lease_lost(tx, id, owner))
            } else {
                Ok(())
            }
        })
    }

    fn fail(&self, id: JobId, owner: &str, error: &TrantorError) -> TrantorResult<JobStatus> {
        let now = self.now_ms();
        let error_json = to_json(error)?;
        self.write(|tx| {
            let row: Option<(i64, i64, bool)> = tx
                .query_row(
                    "SELECT attempts, max_attempts, rerun FROM job_queue \
                     WHERE id = ?1 AND status = 'running' AND lease_owner = ?2",
                    params![id.0, owner],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()
                .map_err(to_err)?;
            let Some((attempts, max_attempts, rerun)) = row else {
                return Err(lease_lost(tx, id, owner));
            };
            let (status, attempts, run_after) = if rerun {
                // New work was requested while this run was going; start fresh.
                (JobStatus::Queued, 0, now)
            } else if error.kind == ErrorKind::Cancelled {
                (JobStatus::Cancelled, attempts, now)
            } else if error.kind.is_retryable() && attempts < max_attempts {
                let delay = retry_delay(u32::try_from(attempts).unwrap_or(u32::MAX));
                (JobStatus::Queued, attempts, now.saturating_add(duration_ms(delay)))
            } else {
                (JobStatus::Failed, attempts, now)
            };
            tx.execute(
                "UPDATE job_queue SET status = ?2, attempts = ?3, run_after = ?4, rerun = 0, \
                   last_error_json = ?5, lease_owner = NULL, lease_expires_at = NULL, updated_at = ?6 \
                 WHERE id = ?1",
                params![
                    id.0,
                    crate::codec::enum_str(&status)?,
                    attempts,
                    run_after,
                    error_json,
                    now
                ],
            )
            .map_err(to_err)?;
            Ok(status)
        })
    }

    fn cancel(&self, id: JobId) -> TrantorResult<()> {
        let now = self.now_ms();
        self.write(|tx| {
            let n = tx
                .execute(
                    "UPDATE job_queue SET status = 'cancelled', rerun = 0, lease_owner = NULL, \
                       lease_expires_at = NULL, updated_at = ?2 \
                     WHERE id = ?1 AND status IN ('queued', 'running')",
                    params![id.0, now],
                )
                .map_err(to_err)?;
            if n == 0 {
                // Already finished is fine; unknown is not.
                load_job(tx, id).map(|_| ())
            } else {
                Ok(())
            }
        })
    }

    fn job(&self, id: JobId) -> TrantorResult<JobRecord> {
        self.read(|conn| load_job(conn, id))
    }

    fn job_counts(&self) -> TrantorResult<JobCounts> {
        self.read(|conn| {
            let mut stmt = conn
                .prepare_cached("SELECT status, COUNT(*) FROM job_queue GROUP BY status")
                .map_err(to_err)?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(to_err)?;
            let mut c = JobCounts::default();
            for row in rows {
                let (status, n) = row.map_err(to_err)?;
                let n = u64::try_from(n).unwrap_or(0);
                match parse_enum::<JobStatus>("job_queue.status", &status)? {
                    JobStatus::Queued => c.queued = n,
                    JobStatus::Running => c.running = n,
                    JobStatus::Succeeded => c.succeeded = n,
                    JobStatus::Failed => c.failed = n,
                    JobStatus::Cancelled => c.cancelled = n,
                }
            }
            Ok(c)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_delay_doubles_and_caps() {
        assert_eq!(retry_delay(1), Duration::from_secs(5));
        assert_eq!(retry_delay(2), Duration::from_secs(10));
        assert_eq!(retry_delay(3), Duration::from_secs(20));
        assert_eq!(retry_delay(40), RETRY_MAX);
    }
}
