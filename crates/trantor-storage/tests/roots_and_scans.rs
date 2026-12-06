//! Roots, scan generations, resumable scans and offline handling
//! (ADR-0002 §6, ADR-0007 §6, SPEC §18).

mod common;

use common::{add_root, base, file, file_with_id};
use trantor_domain::ports::{DiscoverySink, JobQueue};
use trantor_domain::{
    ErrorKind, FileState, JobKind, NewRoot, RootKind, RootPolicy, RootState, SearchRequest,
};
use trantor_storage::{FileRepository, RootRepository, SearchRepository, Store};

#[test]
fn added_root_round_trips() {
    let store = Store::open_in_memory().expect("store");
    let mut new = NewRoot::new(base().join("Docs"));
    new.kind = RootKind::Removable;
    new.policy.exclude_globs.push("**/drafts/**".into());
    new.volume.volume_serial = Some(u64::MAX);
    let added = store.add_root(new.clone()).expect("add");
    let loaded = store.root(added.id).expect("load");
    assert_eq!(loaded, added);
    assert_eq!(loaded.path, new.path);
    assert_eq!(loaded.kind, RootKind::Removable);
    assert_eq!(loaded.policy, new.policy);
    assert_eq!(loaded.state, RootState::NotScanned);
    assert_eq!(store.roots().expect("list"), vec![added]);
}

#[test]
fn overlapping_roots_are_refused() {
    let store = Store::open_in_memory().expect("store");
    add_root(&store, "data");
    for overlapping in ["data", "data/inner"] {
        let err = store
            .add_root(NewRoot::new(base().join(overlapping)))
            .expect_err(overlapping);
        assert_eq!(err.kind, ErrorKind::InvalidInput, "{overlapping}");
    }
    let err = store.add_root(NewRoot::new(base())).expect_err("parent");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    // Shares a prefix but is a sibling, not a parent.
    add_root(&store, "database");
    assert_eq!(store.roots().expect("list").len(), 2);
}

#[test]
fn network_root_requires_opt_in_and_paths_must_be_absolute() {
    let store = Store::open_in_memory().expect("store");
    let mut new = NewRoot::new(base().join("share"));
    new.kind = RootKind::Network;
    assert_eq!(
        store.add_root(new.clone()).expect_err("refused").kind,
        ErrorKind::Config
    );
    new.policy.allow_network = true;
    store.add_root(new).expect("allowed after opt-in");

    let err = store
        .add_root(NewRoot::new("relative/dir"))
        .expect_err("relative");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
}

#[test]
fn unknown_root_is_not_found() {
    let store = Store::open_in_memory().expect("store");
    let id = trantor_domain::RootId::new(42);
    assert_eq!(store.root(id).expect_err("root").kind, ErrorKind::NotFound);
    assert_eq!(
        store.begin_scan(id).expect_err("scan").kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        store
            .set_root_state(id, RootState::Paused)
            .expect_err("state")
            .kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        store
            .update_policy(id, &RootPolicy::default())
            .expect_err("policy")
            .kind,
        ErrorKind::NotFound
    );
}

#[test]
fn first_scan_then_complete() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let session = store.begin_scan(root.id).expect("begin");
    assert_eq!(session.generation, 1);
    assert!(!session.resumed);
    assert_eq!(
        store.root(root.id).expect("root").state,
        RootState::Scanning
    );

    let sink = store.scan_sink(&session);
    sink.accept_batch(vec![file(&root, "a.txt"), file(&root, "b/c.txt")])
        .expect("batch");
    assert_eq!(sink.totals().inserted, 2);
    assert_eq!(
        store
            .complete_scan(root.id, session.generation)
            .expect("complete"),
        0
    );

    let r = store.root(root.id).expect("root");
    assert_eq!(r.state, RootState::Idle);
    assert_eq!(r.scan_generation, 1);
    assert!(r.last_scan_completed_at.is_some());
    // Completing twice is refused.
    assert_eq!(
        store.complete_scan(root.id, 1).expect_err("closed").kind,
        ErrorKind::InvalidInput
    );
}

/// SPEC §18: "Initial scan stopped at 40% and restarted: resumes, no
/// lost/duplicate file records". Uses a file database and reopens it.
#[test]
fn interrupted_scan_resumes_without_duplicates() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("trantor.sqlite3");
    let rels: Vec<String> = (0..10).map(|i| format!("docs/file_{i:02}.txt")).collect();

    let root = {
        let store = Store::open(&db).expect("open");
        let root = add_root(&store, "r");
        let session = store.begin_scan(root.id).expect("begin");
        let sink = store.scan_sink(&session);
        let batch = rels[..4].iter().map(|r| file(&root, r)).collect();
        sink.accept_batch(batch).expect("first 40%");
        store
            .save_scan_checkpoint(root.id, session.generation, "docs/file_03.txt")
            .expect("checkpoint");
        root
        // Store dropped here: simulated crash/restart.
    };

    let store = Store::open(&db).expect("reopen");
    let session = store.begin_scan(root.id).expect("resume");
    assert!(session.resumed);
    assert_eq!(session.generation, 1);
    assert_eq!(session.checkpoint.as_deref(), Some("docs/file_03.txt"));
    // The enumerator re-sends some already stored files around the checkpoint.
    let sink = store.scan_sink(&session);
    let batch = rels[3..].iter().map(|r| file(&root, r)).collect();
    sink.accept_batch(batch).expect("rest");
    assert_eq!(sink.totals().inserted, 6);
    assert_eq!(sink.totals().unchanged, 1);
    assert_eq!(
        store
            .complete_scan(root.id, session.generation)
            .expect("complete"),
        0
    );

    let coverage = store.coverage(Some(root.id)).expect("coverage");
    assert_eq!(coverage.present, 10);
    assert_eq!(coverage.total(), 10);
    store.integrity_check().expect("integrity");
}

#[test]
fn files_not_seen_by_a_completed_scan_become_missing_and_can_return() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let s1 = store.begin_scan(root.id).expect("begin");
    store
        .upsert_discovered(
            root.id,
            s1.generation,
            &[file(&root, "keep.txt"), file(&root, "gone.txt")],
        )
        .expect("upsert");
    store
        .complete_scan(root.id, s1.generation)
        .expect("complete");

    let s2 = store.begin_scan(root.id).expect("begin 2");
    assert_eq!(s2.generation, 2);
    assert!(!s2.resumed);
    store
        .upsert_discovered(root.id, s2.generation, &[file(&root, "keep.txt")])
        .expect("upsert");
    assert_eq!(
        store
            .complete_scan(root.id, s2.generation)
            .expect("complete"),
        1
    );
    let gone = store
        .file_by_path(&base().join("r").join("gone.txt"))
        .expect("lookup")
        .expect("tombstone kept");
    assert_eq!(gone.state, FileState::Missing);

    let s3 = store.begin_scan(root.id).expect("begin 3");
    store
        .upsert_discovered(
            root.id,
            s3.generation,
            &[file(&root, "keep.txt"), file(&root, "gone.txt")],
        )
        .expect("upsert");
    store
        .complete_scan(root.id, s3.generation)
        .expect("complete");
    assert_eq!(store.file(gone.id).expect("file").state, FileState::Present);
}

/// SPEC §18: "Directory disappears because removable drive unplugged: root
/// becomes offline, not mass deletion".
#[test]
fn offline_root_changes_no_file_rows() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "usb");
    let s = store.begin_scan(root.id).expect("begin");
    let out = store
        .upsert_discovered(
            root.id,
            s.generation,
            &[file(&root, "a.txt"), file(&root, "b.txt")],
        )
        .expect("upsert");
    store
        .complete_scan(root.id, s.generation)
        .expect("complete");

    // Unplugged during the next scan.
    let s2 = store.begin_scan(root.id).expect("begin 2");
    store
        .set_root_state(root.id, RootState::Offline)
        .expect("offline");
    assert_eq!(
        store
            .complete_scan(root.id, s2.generation)
            .expect_err("refused")
            .kind,
        ErrorKind::Offline
    );
    assert_eq!(
        store.begin_scan(root.id).expect_err("refused").kind,
        ErrorKind::Offline
    );
    assert_eq!(
        store
            .upsert_discovered(root.id, s2.generation, &[file(&root, "c.txt")])
            .expect_err("refused")
            .kind,
        ErrorKind::Offline
    );

    let c = store.coverage(Some(root.id)).expect("coverage");
    assert_eq!((c.offline, c.present, c.missing), (2, 0, 0));
    let a = store.file(out.inserted[0]).expect("file");
    assert_eq!(a.state, FileState::Offline);

    // Hidden from default search, shown (as offline) on request.
    let mut req = SearchRequest::new("a.txt");
    let cancel = trantor_domain::CancelToken::new();
    assert!(store.find(&req, &cancel).expect("search").hits.is_empty());
    req.filters.include_non_present = true;
    let hits = store.find(&req, &cancel).expect("search").hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].state, FileState::Offline);

    // Plugged back in: the interrupted generation resumes; nothing was lost.
    store
        .set_root_state(root.id, RootState::Idle)
        .expect("online");
    let s3 = store.begin_scan(root.id).expect("resume");
    assert!(s3.resumed);
    assert_eq!(store.file(a.id).expect("file").state, FileState::Present);
}

#[test]
fn stale_generation_is_refused() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let s = store.begin_scan(root.id).expect("begin");
    let err = store
        .upsert_discovered(root.id, s.generation + 1, &[file(&root, "a.txt")])
        .expect_err("future generation");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    store
        .complete_scan(root.id, s.generation)
        .expect("complete");
    let err = store
        .upsert_discovered(root.id, s.generation, &[file(&root, "a.txt")])
        .expect_err("closed generation");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
}

#[test]
fn forgetting_a_root_deletes_its_index_data_only() {
    let store = Store::open_in_memory().expect("store");
    let keep = add_root(&store, "keep");
    let forget = add_root(&store, "forget");
    for root in [&keep, &forget] {
        let s = store.begin_scan(root.id).expect("begin");
        let out = store
            .upsert_discovered(
                root.id,
                s.generation,
                &[file_with_id(root, "notes/plan.md", 1)],
            )
            .expect("upsert");
        store
            .enqueue(
                &JobKind::HashFile {
                    file_id: out.inserted[0],
                },
                0,
            )
            .expect("job");
        store
            .enqueue(&JobKind::Reconcile { root_id: root.id }, 0)
            .expect("job");
        store
            .complete_scan(root.id, s.generation)
            .expect("complete");
    }
    store.forget_root(forget.id).expect("forget");
    assert_eq!(
        store.root(forget.id).expect_err("gone").kind,
        ErrorKind::NotFound
    );
    assert_eq!(store.coverage(None).expect("coverage").total(), 1);
    assert_eq!(store.job_counts().expect("jobs").queued, 2);
    let hits = store
        .find(
            &SearchRequest::new("plan"),
            &trantor_domain::CancelToken::new(),
        )
        .expect("search")
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].root_id, keep.id);
    store
        .integrity_check()
        .expect("fts and foreign keys consistent");
}
