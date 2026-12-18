//! Duplicate detection storage: size-first work list, hashes, failures,
//! staleness and duplicate listings. All data is synthetic.

mod common;

use common::{add_root, file};
use trantor_domain::{FileRecord, ScanRoot};
use trantor_storage::{FileRepository, ListFilter, RootRepository, Store};

fn scan(store: &Store, root: &ScanRoot, files: &[(&str, u64)]) {
    let s = store.begin_scan(root.id).expect("begin");
    let batch: Vec<_> = files
        .iter()
        .map(|(n, size)| {
            let mut f = file(root, n);
            f.size_bytes = *size;
            f
        })
        .collect();
    store
        .upsert_discovered(root.id, s.generation, &batch)
        .expect("upsert");
    store
        .complete_scan(root.id, s.generation)
        .expect("complete");
}

fn record(store: &Store, root: &ScanRoot, rel: &str) -> FileRecord {
    let mut p = root.path.clone();
    p.extend(rel.split('/'));
    store.file_by_path(&p).expect("lookup").expect("exists")
}

fn names(files: &[FileRecord]) -> Vec<String> {
    files.iter().map(|f| f.file_name().to_owned()).collect()
}

const FILES: &[(&str, u64)] = &[
    ("a.jpg", 100),
    ("b.jpg", 100),
    ("c.jpg", 100),
    ("unique.pdf", 555),
    ("empty1.txt", 0),
    ("empty2.txt", 0),
    ("x.pdf", 900),
    ("y.pdf", 900),
];

#[test]
fn only_same_size_non_empty_files_are_queued() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "pics");
    scan(&store, &root, FILES);
    let pending = store.pending_hash(100).expect("pending");
    assert_eq!(
        names(&pending),
        ["a.jpg", "b.jpg", "c.jpg", "x.pdf", "y.pdf"]
    );
    assert_eq!(store.pending_hash_count().expect("count"), 5);
}

#[test]
fn most_copies_come_first_even_across_pages() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "pics");
    scan(&store, &root, FILES);
    for name in ["a.jpg", "b.jpg", "c.jpg", "x.pdf", "y.pdf"] {
        let f = record(&store, &root, name);
        let hash = if name.ends_with("jpg") { 1 } else { 2 };
        assert!(store.save_hash(&f, &[hash; 32]).expect("save"));
    }
    let page = |offset| {
        store
            .list_duplicates(&ListFilter::default(), offset, 2)
            .expect("page")
    };
    assert_eq!(names(&page(0).files), ["a.jpg", "b.jpg"]);
    assert_eq!(names(&page(2).files), ["c.jpg", "x.pdf"]);
    assert_eq!(names(&page(4).files), ["y.pdf"]);
}

#[test]
fn hashes_form_sets_and_listing_groups_copies() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "pics");
    scan(&store, &root, FILES);
    for (name, h) in [
        ("a.jpg", 1u8),
        ("b.jpg", 1),
        ("c.jpg", 2),
        ("x.pdf", 3),
        ("y.pdf", 3),
    ] {
        let f = record(&store, &root, name);
        assert!(store.save_hash(&f, &[h; 32]).expect("save"));
    }
    assert_eq!(store.pending_hash_count().expect("count"), 0);

    let rows = store.duplicate_rows(None).expect("rows");
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.files == 2));

    let page = store
        .list_duplicates(&ListFilter::default(), 0, 50)
        .expect("list");
    // Largest set first, copies adjacent; c.jpg has no copy.
    assert_eq!(names(&page.files), ["x.pdf", "y.pdf", "a.jpg", "b.jpg"]);
    assert_eq!((page.total_sets, page.total_files), (2, 4));
    assert_eq!(page.extra_bytes, 900 + 100);

    let images = ListFilter {
        extensions: Some(vec!["jpg".into()]),
        ..ListFilter::default()
    };
    let page = store.list_duplicates(&images, 0, 1).expect("page");
    assert_eq!(names(&page.files), ["a.jpg"]);
    assert_eq!((page.total_sets, page.total_files), (1, 2));
}

#[test]
fn stale_save_is_refused_and_change_requeues() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "pics");
    scan(&store, &root, FILES);
    let a = record(&store, &root, "a.jpg");
    let b = record(&store, &root, "b.jpg");
    assert!(store.save_hash(&a, &[1; 32]).expect("save"));
    assert!(store.save_hash(&b, &[1; 32]).expect("save"));
    assert_eq!(store.duplicate_rows(None).expect("rows").len(), 1);

    // b.jpg changes on disk: its hash is cleared and it is queued again.
    let changed: Vec<(&str, u64)> = FILES
        .iter()
        .map(|(n, s)| if *n == "b.jpg" { (*n, 101) } else { (*n, *s) })
        .chain([("b2.jpg", 101)])
        .collect();
    scan(&store, &root, &changed);
    assert!(store.duplicate_rows(None).expect("rows").is_empty());
    let pending = names(&store.pending_hash(100).expect("pending"));
    assert!(pending.contains(&"b.jpg".to_owned()));
    // The old record (size 100) no longer describes the file.
    assert!(!store.save_hash(&b, &[1; 32]).expect("stale"));
}

#[test]
fn failures_are_not_retried_until_the_file_changes() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "pics");
    scan(&store, &root, FILES);
    let a = record(&store, &root, "a.jpg");
    assert!(store.mark_hash_failed(&a, "locked").expect("mark"));
    assert!(!names(&store.pending_hash(100).expect("p")).contains(&"a.jpg".to_owned()));

    let changed: Vec<(&str, u64)> = FILES
        .iter()
        .map(|(n, s)| if *n == "a.jpg" { (*n, 900) } else { (*n, *s) })
        .collect();
    scan(&store, &root, &changed);
    assert!(names(&store.pending_hash(100).expect("p")).contains(&"a.jpg".to_owned()));
}

#[test]
fn removed_root_drops_its_duplicates() {
    let store = Store::open_in_memory().expect("store");
    let one = add_root(&store, "one");
    let two = add_root(&store, "two");
    scan(&store, &one, &[("a.bin", 10)]);
    scan(&store, &two, &[("a.bin", 10)]);
    for r in [&one, &two] {
        let f = record(&store, r, "a.bin");
        assert!(store.save_hash(&f, &[9; 32]).expect("save"));
    }
    assert_eq!(store.duplicate_rows(None).expect("rows").len(), 1);
    assert!(store.duplicate_rows(Some(one.id)).expect("rows").is_empty());
    store.forget_root(two.id).expect("forget");
    assert!(store.duplicate_rows(None).expect("rows").is_empty());
}

#[test]
fn cloud_only_and_sensitive_files_are_never_read() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "mixed");
    let s = store.begin_scan(root.id).expect("begin");
    let batch: Vec<_> = [
        ("big1.mkv", Some("metadata only: too large")),
        ("big2.mkv", Some("metadata only: file type")),
        ("cloud.mkv", Some("cloud-only: content not indexed")),
        ("id_rsa", Some("sensitive name")),
    ]
    .into_iter()
    .map(|(n, reason)| {
        let mut f = file(&root, n);
        f.skip_reason = reason.map(str::to_owned);
        f
    })
    .collect();
    store
        .upsert_discovered(root.id, s.generation, &batch)
        .expect("upsert");
    store.complete_scan(root.id, s.generation).expect("done");
    assert_eq!(
        names(&store.pending_hash(10).expect("pending")),
        ["big1.mkv", "big2.mkv"]
    );
}
