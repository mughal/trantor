//! Store lifecycle: file databases, reader pool, schema guards.

mod common;

use common::{add_root, file};
use std::sync::Arc;
use trantor_domain::{CancelToken, ErrorKind, SearchRequest};
use trantor_storage::{FileRepository, RootRepository, SearchRepository, Store, StoreOptions};

#[test]
fn readers_see_committed_writes_while_writer_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(
        Store::open_with(
            &dir.path().join("t.sqlite3"),
            StoreOptions {
                readers: 2,
                ..StoreOptions::default()
            },
        )
        .expect("open"),
    );
    let root = add_root(&store, "r");
    let session = store.begin_scan(root.id).expect("begin");

    let writer = {
        let store = Arc::clone(&store);
        let root = root.clone();
        std::thread::spawn(move || {
            for batch in 0..20 {
                let files: Vec<_> = (0..50)
                    .map(|i| file(&root, &format!("dir{batch}/report_{i}.txt")))
                    .collect();
                store
                    .upsert_discovered(root.id, session.generation, &files)
                    .expect("batch");
            }
        })
    };
    let readers: Vec<_> = (0..3)
        .map(|_| {
            let store = Arc::clone(&store);
            std::thread::spawn(move || {
                let mut last = 0;
                for _ in 0..30 {
                    let total = store
                        .find(&SearchRequest::new("report"), &CancelToken::new())
                        .expect("search during writes")
                        .total
                        .unwrap_or(0);
                    assert!(total >= last, "committed rows never disappear");
                    assert_eq!(total % 50, 0, "batches are atomic");
                    last = total;
                }
            })
        })
        .collect();
    writer.join().expect("writer");
    for r in readers {
        r.join().expect("reader");
    }
    let page = store
        .find(&SearchRequest::new("report"), &CancelToken::new())
        .expect("search");
    assert_eq!(page.total, Some(1_000));
    store.integrity_check().expect("integrity");
    store.checkpoint().expect("wal checkpoint");
}

#[test]
fn database_from_newer_build_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("t.sqlite3");
    drop(Store::open(&db).expect("create"));
    {
        let conn = rusqlite::Connection::open(&db).expect("raw");
        conn.pragma_update(None, "user_version", trantor_storage::latest_version() + 1)
            .expect("bump");
    }
    let err = Store::open(&db).expect_err("newer schema");
    assert_eq!(err.kind, ErrorKind::Storage);
}

#[test]
fn corrupt_file_is_reported_not_overwritten() {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = dir.path().join("t.sqlite3");
    std::fs::write(
        &db,
        b"this is not a sqlite database, it is synthetic junk......",
    )
    .expect("write");
    let err = Store::open(&db).expect_err("corrupt");
    assert_eq!(err.kind, ErrorKind::Storage);
    assert!(
        std::fs::read(&db)
            .expect("read")
            .starts_with(b"this is not"),
        "left untouched"
    );
}

#[test]
fn schema_version_is_latest() {
    let store = Store::open_in_memory().expect("store");
    assert_eq!(
        store.schema_version().expect("v"),
        trantor_storage::latest_version()
    );
    assert_eq!(trantor_storage::latest_version(), 2);
}
