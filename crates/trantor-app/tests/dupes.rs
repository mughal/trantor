//! End-to-end duplicate detection over a synthetic folder tree.

use std::path::Path;
use trantor_app::{AppCommands, BrowseRequest, FileCategory, LocalApp, LocalOptions};
use trantor_domain::{CancelToken, HashState};

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    std::fs::write(p, bytes).expect("write");
}

#[test]
fn copies_are_found_grouped_and_counted_per_type() {
    let files = tempfile::tempdir().expect("tempdir");
    let d = files.path();
    // Three copies of one photo, two of another, one same-size different
    // photo, a unique-size file, and a photo copy saved as .bak.
    write(d, "photos/a.jpg", b"PHOTO-ONE-bytes");
    write(d, "backup/a copy.jpg", b"PHOTO-ONE-bytes");
    write(d, "old/a.jpg", b"PHOTO-ONE-bytes");
    write(d, "photos/b.png", b"photo two");
    write(d, "backup/b.png", b"photo two");
    write(d, "photos/c.jpg", b"PHOTO-TWO-bytes");
    write(d, "notes/unique.txt", b"nothing else is this long");
    write(d, "misc/a.jpg.bak", b"PHOTO-ONE-bytes");

    let data = tempfile::tempdir().expect("data");
    let app = LocalApp::open_with(
        &data.path().join("trantor.sqlite3"),
        LocalOptions {
            background_indexer: false,
        },
    )
    .expect("open");
    let root = app.add_root(d).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");

    let before = app.duplicate_counts(None).expect("counts");
    assert_eq!(before.all.sets, 0);
    assert_eq!(before.pending, 7, "unique-size file is never read");
    assert_eq!(app.index_health().expect("health").duplicates_pending, 7);

    let report = trantor_app::dupes::hash_batch(app.store(), &|| false).expect("hash");
    assert_eq!(report.hashed, 7);

    let counts = app.duplicate_counts(None).expect("counts");
    assert_eq!(counts.pending, 0);
    let images = counts.get(FileCategory::Images);
    assert_eq!((images.sets, images.files), (2, 5));
    // Overall, the .bak joins the first photo's set.
    assert_eq!((counts.all.sets, counts.all.files), (2, 6));
    assert_eq!(counts.get(FileCategory::Docs).sets, 0);

    let page = app
        .list_duplicates(&BrowseRequest {
            category: Some(FileCategory::Images),
            ..BrowseRequest::default()
        })
        .expect("list");
    assert_eq!((page.total_sets, page.total_files), (2, 5));
    let hashes: Vec<_> = page
        .files
        .iter()
        .map(|f| match &f.content_hash {
            HashState::Hashed(h) => h.clone(),
            other => panic!("not hashed: {other:?}"),
        })
        .collect();
    // Copies of a set are adjacent: three of one hash, then two of another.
    assert_eq!(hashes[0], hashes[1]);
    assert_eq!(hashes[1], hashes[2]);
    assert_ne!(hashes[2], hashes[3]);
    assert_eq!(hashes[3], hashes[4]);

    // Nothing left to do: a second batch reads nothing.
    let again = trantor_app::dupes::hash_batch(app.store(), &|| false).expect("hash");
    assert_eq!(again.processed(), 0);
}

#[test]
fn stop_interrupts_hashing_without_recording_anything() {
    let files = tempfile::tempdir().expect("tempdir");
    write(files.path(), "a.bin", b"same");
    write(files.path(), "b.bin", b"same");
    let data = tempfile::tempdir().expect("data");
    let app = LocalApp::open_with(
        &data.path().join("trantor.sqlite3"),
        LocalOptions {
            background_indexer: false,
        },
    )
    .expect("open");
    let root = app.add_root(files.path()).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    let report = trantor_app::dupes::hash_batch(app.store(), &|| true).expect("hash");
    assert_eq!(report.processed(), 0);
    assert_eq!(app.duplicate_counts(None).expect("c").pending, 2);
}

#[test]
fn file_changed_since_scan_is_not_hashed() {
    let files = tempfile::tempdir().expect("tempdir");
    write(files.path(), "a.bin", b"same");
    write(files.path(), "b.bin", b"same");
    let data = tempfile::tempdir().expect("data");
    let app = LocalApp::open_with(
        &data.path().join("trantor.sqlite3"),
        LocalOptions {
            background_indexer: false,
        },
    )
    .expect("open");
    let root = app.add_root(files.path()).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    write(files.path(), "b.bin", b"different and longer");
    let report = trantor_app::dupes::hash_batch(app.store(), &|| false).expect("hash");
    assert_eq!((report.hashed, report.failed), (1, 1));
    assert_eq!(app.duplicate_counts(None).expect("c").all.sets, 0);
    // A rescan sees the change; b.bin no longer has a same-size partner.
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("rescan");
    assert_eq!(app.duplicate_counts(None).expect("c").pending, 0);
}
