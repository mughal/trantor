//! Durable job queue: dedupe, leases, retries, restart persistence.

mod common;

use common::{add_root, file};
use std::time::Duration;
use trantor_domain::{ErrorKind, JobKind, JobStatus, RootId, ScanRoot, TrantorError};
use trantor_storage::jobs::retry_delay;
use trantor_storage::{Clock, FileRepository, JobQueue, ManualClock, RootRepository, Store};

const LEASE: Duration = Duration::from_secs(60);

fn store_with_clock() -> (Store, ManualClock, ScanRoot) {
    let (clock, handle) = Clock::manual(1_800_000_000_000);
    let store = Store::open_in_memory_with_clock(clock).expect("store");
    let root = add_root(&store, "r");
    (store, handle, root)
}

fn scan(root: RootId) -> JobKind {
    JobKind::ScanRoot { root_id: root }
}

#[test]
fn enqueue_deduplicates_and_keeps_highest_priority() {
    let (store, _, root) = store_with_clock();
    let a = store.enqueue(&scan(root.id), 1).expect("enqueue");
    let b = store.enqueue(&scan(root.id), 5).expect("dedupe");
    let c = store.enqueue(&scan(root.id), 0).expect("dedupe");
    assert_eq!((a, b), (a, c));
    let job = store.job(a).expect("job");
    assert_eq!(job.priority, 5);
    assert_eq!(job.status, JobStatus::Queued);
    assert_eq!(job.kind, scan(root.id));
    assert_eq!(store.job_counts().expect("counts").queued, 1);
}

#[test]
fn lease_order_is_priority_then_fifo() {
    let (store, _, root) = store_with_clock();
    let low = store
        .enqueue(&JobKind::Reconcile { root_id: root.id }, 0)
        .expect("q");
    let high = store.enqueue(&scan(root.id), 10).expect("q");
    let s = store.begin_scan(root.id).expect("begin");
    let f = store
        .upsert_discovered(root.id, s.generation, &[file(&root, "a.txt")])
        .expect("f")
        .inserted[0];
    let low2 = store
        .enqueue(&JobKind::HashFile { file_id: f }, 0)
        .expect("q");

    let order: Vec<_> = std::iter::from_fn(|| store.lease("w", LEASE).expect("lease"))
        .map(|j| j.id)
        .collect();
    assert_eq!(order, vec![high, low, low2]);
    assert_eq!(store.job_counts().expect("counts").running, 3);
}

#[test]
fn lease_sets_attempts_and_complete_succeeds() {
    let (store, _, root) = store_with_clock();
    let id = store.enqueue(&scan(root.id), 0).expect("q");
    let job = store.lease("w1", LEASE).expect("lease").expect("job");
    assert_eq!(
        (job.id, job.status, job.attempts),
        (id, JobStatus::Running, 1)
    );
    assert!(job.lease_expires_at.is_some());
    assert!(
        store.lease("w2", LEASE).expect("lease").is_none(),
        "already leased"
    );
    store.complete(id, "w1").expect("complete");
    let job = store.job(id).expect("job");
    assert_eq!(job.status, JobStatus::Succeeded);
    assert_eq!(job.lease_expires_at, None);

    // A finished job is queued again from scratch when re-enqueued.
    assert_eq!(store.enqueue(&scan(root.id), 0).expect("again"), id);
    let job = store.job(id).expect("job");
    assert_eq!((job.status, job.attempts), (JobStatus::Queued, 0));
}

#[test]
fn reenqueue_while_running_reruns_after_completion() {
    let (store, _, root) = store_with_clock();
    let id = store.enqueue(&scan(root.id), 0).expect("q");
    store.lease("w", LEASE).expect("lease").expect("job");
    store.enqueue(&scan(root.id), 0).expect("re-enqueue");
    assert_eq!(store.job(id).expect("job").status, JobStatus::Running);
    store.complete(id, "w").expect("complete");
    assert_eq!(store.job(id).expect("job").status, JobStatus::Queued);
    assert!(store.lease("w", LEASE).expect("lease").is_some());
}

/// SPEC §14: incomplete job leases expire and jobs requeue idempotently.
#[test]
fn expired_lease_is_reclaimed_and_old_worker_loses_it() {
    let (store, clock, root) = store_with_clock();
    let id = store.enqueue(&scan(root.id), 0).expect("q");
    store.lease("dead", LEASE).expect("lease").expect("job");
    store
        .save_job_checkpoint(id, "dead", "{\"cursor\":\"docs/m\"}")
        .expect("checkpoint");

    clock.advance(LEASE / 2);
    store
        .renew_lease(id, "dead", LEASE)
        .expect("renew while alive");
    clock.advance(LEASE / 2);
    assert!(
        store.lease("other", LEASE).expect("lease").is_none(),
        "renewed lease still valid"
    );

    clock.advance(LEASE);
    let job = store
        .lease("other", LEASE)
        .expect("lease")
        .expect("reclaimed");
    assert_eq!(job.id, id);
    assert_eq!(job.attempts, 2);
    assert_eq!(
        job.checkpoint.as_deref(),
        Some("{\"cursor\":\"docs/m\"}"),
        "resumes from checkpoint"
    );

    for err in [
        store.complete(id, "dead").expect_err("complete"),
        store.renew_lease(id, "dead", LEASE).expect_err("renew"),
        store
            .save_job_checkpoint(id, "dead", "x")
            .expect_err("checkpoint"),
        store
            .fail(id, "dead", &TrantorError::internal("x"))
            .expect_err("fail"),
    ] {
        assert_eq!(err.kind, ErrorKind::Busy);
    }
    store.complete(id, "other").expect("new owner completes");
}

#[test]
fn retryable_failures_back_off_then_fail_permanently() {
    let (store, clock, root) = store_with_clock();
    let id = store.enqueue(&scan(root.id), 0).expect("q");
    let busy = TrantorError::new(ErrorKind::Busy, "file locked");
    for attempt in 1..=4u32 {
        let job = store.lease("w", LEASE).expect("lease").expect("job");
        assert_eq!(job.attempts, attempt);
        assert_eq!(store.fail(id, "w", &busy).expect("fail"), JobStatus::Queued);
        assert!(
            store.lease("w", LEASE).expect("lease").is_none(),
            "backing off"
        );
        clock.advance(retry_delay(attempt));
    }
    store
        .lease("w", LEASE)
        .expect("lease")
        .expect("5th attempt");
    assert_eq!(store.fail(id, "w", &busy).expect("fail"), JobStatus::Failed);
    let job = store.job(id).expect("job");
    assert_eq!(job.status, JobStatus::Failed);
    assert_eq!(job.last_error, Some(busy));
    assert_eq!(store.job_counts().expect("counts").failed, 1);
}

#[test]
fn non_retryable_failure_and_cancellation() {
    let (store, _, root) = store_with_clock();
    let id = store.enqueue(&scan(root.id), 0).expect("q");
    store.lease("w", LEASE).expect("lease");
    let err = TrantorError::new(ErrorKind::Encrypted, "password protected");
    assert_eq!(store.fail(id, "w", &err).expect("fail"), JobStatus::Failed);

    let id2 = store
        .enqueue(&JobKind::Reconcile { root_id: root.id }, 0)
        .expect("q");
    store.cancel(id2).expect("cancel queued");
    assert_eq!(store.job(id2).expect("job").status, JobStatus::Cancelled);
    store.cancel(id2).expect("cancel is idempotent");
    assert!(store.lease("w", LEASE).expect("lease").is_none());

    let id3 = store
        .enqueue(&scan(root.id), 0)
        .expect("requeue failed job");
    assert_eq!(id3, id);
    store.lease("w", LEASE).expect("lease");
    assert_eq!(
        store
            .fail(id, "w", &TrantorError::cancelled())
            .expect("fail"),
        JobStatus::Cancelled
    );

    let missing = trantor_domain::JobId::new(999);
    assert_eq!(
        store.cancel(missing).expect_err("unknown").kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        store.job(missing).expect_err("unknown").kind,
        ErrorKind::NotFound
    );
}

#[test]
fn jobs_for_unknown_targets_are_refused() {
    let (store, _, _) = store_with_clock();
    let err = store
        .enqueue(
            &JobKind::HashFile {
                file_id: trantor_domain::FileId::new(12345),
            },
            0,
        )
        .expect_err("no such file");
    assert_eq!(err.kind, ErrorKind::NotFound);
}

/// SPEC §14: app restarts preserve the job queue.
#[test]
fn queue_survives_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("trantor.sqlite3");
    let (id, root) = {
        let store = Store::open(&db).expect("open");
        let root = add_root(&store, "r");
        let id = store.enqueue(&scan(root.id), 3).expect("q");
        store
            .lease("w", Duration::ZERO)
            .expect("lease")
            .expect("job");
        (id, root)
    };
    let store = Store::open(&db).expect("reopen");
    let job = store
        .lease("w2", LEASE)
        .expect("lease")
        .expect("expired lease requeued");
    assert_eq!((job.id, job.kind, job.attempts), (id, scan(root.id), 2));
}
