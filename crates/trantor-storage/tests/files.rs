//! File records: upsert semantics, renames, hard links, path history.

mod common;

use common::{add_root, base, file, file_with_id};
use trantor_domain::{
    ErrorKind, ExtractorStatus, FileIdentity, FileState, HashState, IndexStage, SearchRequest,
};
use trantor_storage::{FileRepository, RootRepository, SearchRepository, Store};

#[test]
fn inserted_record_round_trips() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let s = store.begin_scan(root.id).expect("begin");
    let mut f = file_with_id(&root, "finance/Budget_Final2.XLSX", u128::MAX - 7);
    f.mime = Some("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet".into());
    f.created_at = Some(time::macros::datetime!(2025-01-02 03:04:05.000000006 UTC));
    let out = store
        .upsert_discovered(root.id, s.generation, &[f.clone()])
        .expect("upsert");
    assert_eq!(out.inserted.len(), 1);

    let rec = store.file(out.inserted[0]).expect("load");
    assert_eq!(rec.root_id, root.id);
    assert_eq!(rec.path, f.path);
    assert_eq!(rec.display_path, "finance/Budget_Final2.XLSX");
    assert_eq!(rec.file_name(), "Budget_Final2.XLSX");
    assert_eq!(rec.extension.as_deref(), Some("xlsx"));
    assert_eq!(rec.identity, f.identity);
    assert_eq!(rec.size_bytes, 1_000);
    assert_eq!(rec.modified_at, f.modified_at);
    assert_eq!(rec.created_at, f.created_at);
    assert_eq!(rec.mime, f.mime);
    assert_eq!(rec.state, FileState::Present);
    assert_eq!(rec.stage, IndexStage::Discovered);
    assert_eq!(rec.extractor, ExtractorStatus::Pending);
    assert_eq!(rec.content_hash, HashState::NotHashed);
    assert_eq!(rec.last_seen_generation, 1);
    assert_eq!(store.file_by_path(&f.path).expect("by path"), Some(rec));
}

#[test]
fn reupsert_detects_unchanged_and_changed() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let s = store.begin_scan(root.id).expect("begin");
    let f = file(&root, "a.txt");
    let id = store
        .upsert_discovered(root.id, 1, std::slice::from_ref(&f))
        .expect("insert")
        .inserted[0];
    store
        .complete_scan(root.id, s.generation)
        .expect("complete");

    let s2 = store.begin_scan(root.id).expect("begin 2");
    let out = store
        .upsert_discovered(root.id, s2.generation, std::slice::from_ref(&f))
        .expect("same");
    assert_eq!(
        (out.inserted.len(), out.changed.len(), out.unchanged),
        (0, 0, 1)
    );
    assert_eq!(store.file(id).expect("file").last_seen_generation, 2);

    let mut edited = f;
    edited.size_bytes = 2_000;
    let out = store
        .upsert_discovered(root.id, s2.generation, &[edited])
        .expect("edited");
    assert_eq!(out.changed, vec![id]);
    let rec = store.file(id).expect("file");
    assert_eq!(rec.size_bytes, 2_000);
    assert_eq!(rec.stage, IndexStage::Discovered);
}

/// SPEC §18: "File renamed without content change: search finds new path;
/// old path history optional; no unnecessary embedding".
#[test]
fn rename_with_stable_identity_keeps_file_id_and_history() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let s = store.begin_scan(root.id).expect("begin");
    let old = file_with_id(&root, "finance/budget_final2.xlsx", 4660);
    let id = store
        .upsert_discovered(root.id, s.generation, std::slice::from_ref(&old))
        .expect("insert")
        .inserted[0];
    store
        .complete_scan(root.id, s.generation)
        .expect("complete");

    let s2 = store.begin_scan(root.id).expect("begin 2");
    let new = file_with_id(&root, "finance/archive/budget_final3.xlsx", 4660);
    let out = store
        .upsert_discovered(root.id, s2.generation, std::slice::from_ref(&new))
        .expect("rename");
    assert_eq!(out.renamed, vec![id]);
    assert!(out.inserted.is_empty());
    assert!(
        out.changed.is_empty(),
        "content unchanged: nothing to re-extract"
    );
    assert_eq!(
        store
            .complete_scan(root.id, s2.generation)
            .expect("complete"),
        0
    );

    let rec = store.file(id).expect("file");
    assert_eq!(rec.path, new.path);
    assert_eq!(rec.display_path, "finance/archive/budget_final3.xlsx");
    assert_eq!(store.file_by_path(&old.path).expect("old"), None);

    let history = store.path_history(id).expect("history");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].path, old.path);
    assert!(history[0].to.is_some());
    assert_eq!(history[1].path, new.path);
    assert!(history[1].to.is_none());

    let cancel = trantor_domain::CancelToken::new();
    let hits = store
        .find(&SearchRequest::new("final3"), &cancel)
        .expect("search")
        .hits;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].file_id, id);
    assert!(
        store
            .find(&SearchRequest::new("final2"), &cancel)
            .expect("search")
            .hits
            .is_empty()
    );
    store
        .integrity_check()
        .expect("fts consistent after rename");
}

#[test]
fn hard_links_seen_in_one_scan_get_separate_rows() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let s = store.begin_scan(root.id).expect("begin");
    let out = store
        .upsert_discovered(
            root.id,
            s.generation,
            &[
                file_with_id(&root, "a/report.pdf", 77),
                file_with_id(&root, "b/report.pdf", 77),
            ],
        )
        .expect("upsert");
    assert_eq!(out.inserted.len(), 2);
    assert!(out.renamed.is_empty());
}

#[test]
fn replaced_file_at_same_path_is_changed_not_renamed() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let s = store.begin_scan(root.id).expect("begin");
    let id = store
        .upsert_discovered(root.id, s.generation, &[file_with_id(&root, "doc.docx", 1)])
        .expect("insert")
        .inserted[0];
    // Atomic save: a new file (new id) replaces the old one at the same path.
    let out = store
        .upsert_discovered(root.id, s.generation, &[file_with_id(&root, "doc.docx", 2)])
        .expect("replace");
    assert_eq!(out.changed, vec![id]);
    assert_eq!(
        store.file(id).expect("file").identity,
        Some(FileIdentity {
            volume_id: 0xDEAD_BEEF,
            file_index: 2
        })
    );
}

#[test]
fn unreadable_files_keep_their_reason() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let s = store.begin_scan(root.id).expect("begin");
    let mut f = file(&root, "locked/secret.db");
    f.state = FileState::Unreadable;
    f.skip_reason = Some("access denied".into());
    let id = store
        .upsert_discovered(root.id, s.generation, &[f])
        .expect("upsert")
        .inserted[0];
    let rec = store.file(id).expect("file");
    assert_eq!(rec.state, FileState::Unreadable);
    assert_eq!(
        rec.extractor,
        ExtractorStatus::Skipped("access denied".into())
    );
    assert_eq!(store.coverage(None).expect("coverage").unreadable, 1);
}

#[test]
fn invalid_batch_is_rejected_atomically() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let s = store.begin_scan(root.id).expect("begin");
    let mut bad = file(&root, "b.txt");
    bad.state = FileState::Missing;
    let err = store
        .upsert_discovered(root.id, s.generation, &[file(&root, "a.txt"), bad])
        .expect_err("scan cannot report missing");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    let err = store
        .upsert_discovered(
            root.id,
            s.generation,
            &[file(&root, "a.txt"), file(&root, "")],
        )
        .expect_err("empty relative path");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    assert_eq!(store.coverage(None).expect("coverage").total(), 0);
}

#[test]
fn unicode_names_round_trip_and_are_searchable() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "corpus");
    let s = store.begin_scan(root.id).expect("begin");
    let f = file(&root, "Unicode_файл_ñ.txt");
    let id = store
        .upsert_discovered(root.id, s.generation, std::slice::from_ref(&f))
        .expect("upsert")
        .inserted[0];
    assert_eq!(store.file(id).expect("file").path, f.path);
    let cancel = trantor_domain::CancelToken::new();
    for q in ["файл", "ФАЙЛ", "ñ"] {
        let hits = store
            .find(&SearchRequest::new(q), &cancel)
            .expect("search")
            .hits;
        assert_eq!(hits.len(), 1, "query {q}");
    }
}

#[test]
fn unknown_file_is_not_found() {
    let store = Store::open_in_memory().expect("store");
    let id = trantor_domain::FileId::new(5);
    assert_eq!(store.file(id).expect_err("file").kind, ErrorKind::NotFound);
    assert_eq!(
        store.path_history(id).expect_err("history").kind,
        ErrorKind::NotFound
    );
    assert_eq!(
        store.file_by_path(&base().join("nope")).expect("lookup"),
        None
    );
}
