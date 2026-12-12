//! File types recognised from content: the work list, stored results,
//! type filters and resets when a file changes. Synthetic data only.

mod common;

use common::{add_root, file};
use trantor_domain::{CancelToken, ScanRoot, SearchRequest};
use trantor_storage::{FileRepository, HitSource, KindSource, ListFilter, RootRepository, Store};

fn rescan(store: &Store, root: &ScanRoot, names: &[&str], size: u64) {
    let s = store.begin_scan(root.id).expect("begin");
    let batch: Vec<_> = names
        .iter()
        .map(|n| {
            let mut f = file(root, n);
            f.size_bytes = size;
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

#[test]
fn detected_kinds_drive_type_filters_until_the_file_changes() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "code");
    let names = ["setup.txt", "app.ts", "clip.ts", "notes.txt"];
    rescan(&store, &root, &names, 1_000);

    let pending = store.pending_kind_checks(1, 100).expect("pending");
    assert_eq!(pending.len(), 4);
    let results: Vec<_> = pending
        .into_iter()
        .map(|c| {
            let found = match c.path.file_name().and_then(|n| n.to_str()) {
                Some("setup.txt") => Some(("exe".to_owned(), KindSource::Signature)),
                Some("clip.ts") => Some(("m2ts".to_owned(), KindSource::Signature)),
                _ => None,
            };
            (c, found)
        })
        .collect();
    store.set_kinds(&results, 1).expect("store");
    assert!(
        store
            .pending_kind_checks(1, 100)
            .expect("pending")
            .is_empty()
    );
    let c = store.kind_counts(1).expect("counts");
    assert_eq!(
        (c.checked, c.pending, c.by_signature, c.by_magika),
        (4, 0, 2, 0)
    );
    // A newer check (Magika installed) looks at every file again.
    assert_eq!(store.kind_counts(2).expect("counts").pending, 4);

    // Counts and filters go by the detected type.
    let mut counts = store.extension_counts(None).expect("counts");
    counts.sort();
    assert_eq!(
        counts,
        vec![
            (Some("exe".into()), 1),
            (Some("m2ts".into()), 1),
            (Some("ts".into()), 1),
            (Some("txt".into()), 1)
        ]
    );
    let programs = ListFilter {
        extensions: Some(vec!["exe".into()]),
        ..ListFilter::default()
    };
    let page = store
        .list_files(&programs, Default::default(), 0, 10)
        .expect("list");
    assert_eq!(page.0.len(), 1);
    assert_eq!(page.0[0].path.file_name().expect("name"), "setup.txt");
    let by_name = store
        .count_by_extension(&SearchRequest::new("clip"), HitSource::Names)
        .expect("count");
    assert_eq!(by_name, vec![(Some("m2ts".into()), 1)]);
    let found = store
        .find_from(
            &SearchRequest::new("setup"),
            HitSource::Names,
            &["exe".into()],
            &CancelToken::new(),
        )
        .expect("find");
    assert_eq!(found.total, Some(0), "excluded as a program");
    let setup = store
        .file_by_path(&{
            let mut p = root.path.clone();
            p.push("setup.txt");
            p
        })
        .expect("lookup")
        .expect("exists");
    assert_eq!(
        store.file_kind(setup.id).expect("kind"),
        Some(("exe".into(), KindSource::Signature))
    );

    // A changed file is checked again and goes by its extension meanwhile.
    rescan(&store, &root, &names, 2_000);
    assert_eq!(store.file_kind(setup.id).expect("kind"), None);
    assert_eq!(store.pending_kind_checks(1, 100).expect("pending").len(), 4);
}

#[test]
fn reset_kind_checks_queues_every_file_again() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "reset");
    rescan(&store, &root, &["a.txt", "b.bin"], 500);
    let pending = store.pending_kind_checks(1, 100).expect("pending");
    let results: Vec<_> = pending
        .into_iter()
        .map(|c| {
            let found = (c.path.file_name().and_then(|n| n.to_str()) == Some("b.bin"))
                .then(|| ("exe".to_owned(), KindSource::Signature));
            (c, found)
        })
        .collect();
    store.set_kinds(&results, 1).expect("store");
    assert!(
        store
            .pending_kind_checks(1, 100)
            .expect("pending")
            .is_empty()
    );

    assert_eq!(store.reset_kind_checks().expect("reset"), 2);
    assert_eq!(store.pending_kind_checks(1, 100).expect("pending").len(), 2);
    assert_eq!(store.reset_kind_checks().expect("again"), 0);
}
