//! Filename / path search through the `SearchRepository` port.

mod common;

use common::{add_root, file};
use time::macros::datetime;
use trantor_domain::{
    CancelToken, ErrorKind, FileState, MatchKind, ScanRoot, SearchMode, SearchRequest,
};
use trantor_storage::{FileRepository, RootRepository, SearchRepository, Store};

fn indexed(names: &[&str]) -> (Store, ScanRoot) {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "demo");
    let s = store.begin_scan(root.id).expect("begin");
    let batch: Vec<_> = names.iter().map(|n| file(&root, n)).collect();
    store
        .upsert_discovered(root.id, s.generation, &batch)
        .expect("upsert");
    store
        .complete_scan(root.id, s.generation)
        .expect("complete");
    (store, root)
}

fn names(store: &Store, req: &SearchRequest) -> Vec<String> {
    store
        .find(req, &CancelToken::new())
        .expect("search")
        .hits
        .into_iter()
        .map(|h| h.display_path)
        .collect()
}

#[test]
fn ranks_exact_then_name_then_path() {
    let (store, _) = indexed(&[
        "budget/notes.txt",
        "finance/budget_final2.xlsx",
        "finance/budget.xlsx",
        "old/budget",
    ]);
    let mut request = SearchRequest::new("Budget");
    request.mode = SearchMode::Filename;
    let page = store.find(&request, &CancelToken::new()).expect("search");
    let got: Vec<_> = page
        .hits
        .iter()
        .map(|h| (h.display_path.as_str(), h.match_kind))
        .collect();
    assert_eq!(
        got,
        vec![
            ("old/budget", MatchKind::ExactFilename),
            ("finance/budget.xlsx", MatchKind::ExactFilename),
            ("finance/budget_final2.xlsx", MatchKind::Filename),
            ("budget/notes.txt", MatchKind::Path),
        ]
    );
    assert_eq!(page.total, Some(4));
    assert_eq!(page.mode_used, SearchMode::Filename);
    assert!(!page.index_incomplete);
}

#[test]
fn substring_short_and_multi_term_queries() {
    let (store, _) = indexed(&[
        "finance/budget_final2.xlsx",
        "finance/q3/forecast.xlsx",
        "engineering/scada_pressure_telemetry.pdf",
    ]);
    assert_eq!(
        names(&store, &SearchRequest::new("final2")),
        vec!["finance/budget_final2.xlsx"]
    );
    assert_eq!(
        names(&store, &SearchRequest::new("q3")),
        vec!["finance/q3/forecast.xlsx"]
    );
    assert_eq!(
        names(&store, &SearchRequest::new("finance xlsx")).len(),
        2,
        "terms are ANDed across the path"
    );
    assert_eq!(
        names(&store, &SearchRequest::new("scada pdf")),
        vec!["engineering/scada_pressure_telemetry.pdf"]
    );
    assert!(names(&store, &SearchRequest::new("scada xlsx")).is_empty());
}

#[test]
fn fts_syntax_in_queries_is_literal() {
    let (store, _) = indexed(&[
        "a/\"quoted\" name.txt",
        "b/plain AND OR NOT.txt",
        "c/x*y.md",
    ]);
    for q in ["\"quoted", "AND OR", "x*y", "NOT.txt", "\"\"\""] {
        // Must not error, whatever the result.
        store
            .find(&SearchRequest::new(q), &CancelToken::new())
            .expect(q);
    }
    assert_eq!(
        names(&store, &SearchRequest::new("\"quoted\"")),
        vec!["a/\"quoted\" name.txt"]
    );
    assert_eq!(names(&store, &SearchRequest::new("x*y")), vec!["c/x*y.md"]);
}

#[test]
fn pagination_is_stable() {
    let rels: Vec<String> = (0..25)
        .map(|i| format!("reports/report_{i:02}.txt"))
        .collect();
    let refs: Vec<&str> = rels.iter().map(String::as_str).collect();
    let (store, _) = indexed(&refs);
    let mut req = SearchRequest::new("report");
    req.limit = 10;
    let mut seen = Vec::new();
    for offset in [0, 10, 20] {
        req.offset = offset;
        let page = store.find(&req, &CancelToken::new()).expect("page");
        assert_eq!(page.total, Some(25));
        seen.extend(page.hits.into_iter().map(|h| h.display_path));
    }
    let mut sorted = seen.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(seen.len(), 25);
    assert_eq!(sorted.len(), 25, "no duplicates across pages");
    assert_eq!(seen, sorted, "deterministic order");
}

#[test]
fn filters_apply_in_sql() {
    let store = Store::open_in_memory().expect("store");
    let a = add_root(&store, "a");
    let b = add_root(&store, "b");
    for root in [&a, &b] {
        let s = store.begin_scan(root.id).expect("begin");
        let mut small = file(root, "plan.md");
        small.size_bytes = 10;
        small.modified_at = Some(datetime!(2024-01-01 0:00 UTC));
        let mut big = file(root, "plan.pdf");
        big.size_bytes = 10_000;
        big.modified_at = Some(datetime!(2026-06-01 0:00 UTC));
        store
            .upsert_discovered(root.id, s.generation, &[small, big])
            .expect("upsert");
        store
            .complete_scan(root.id, s.generation)
            .expect("complete");
    }
    let base = SearchRequest::new("plan");
    assert_eq!(names(&store, &base).len(), 4);

    let mut r = base.clone();
    r.filters.roots = vec![b.id];
    let hits = store.find(&r, &CancelToken::new()).expect("search").hits;
    assert!(hits.len() == 2 && hits.iter().all(|h| h.root_id == b.id));

    let mut r = base.clone();
    r.filters.extensions = vec!["PDF".into()];
    assert_eq!(names(&store, &r), vec!["plan.pdf", "plan.pdf"]);

    let mut r = base.clone();
    r.filters.min_size_bytes = Some(100);
    r.filters.max_size_bytes = Some(20_000);
    assert_eq!(names(&store, &r).len(), 2);

    let mut r = base.clone();
    r.filters.modified_after = Some(datetime!(2025-01-01 0:00 UTC));
    assert_eq!(names(&store, &r), vec!["plan.pdf", "plan.pdf"]);
    r.filters.modified_after = None;
    r.filters.modified_before = Some(datetime!(2025-01-01 0:00 UTC));
    assert_eq!(names(&store, &r), vec!["plan.md", "plan.md"]);
}

#[test]
fn missing_and_excluded_files_are_hidden() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let s = store.begin_scan(root.id).expect("begin");
    let mut excluded = file(&root, "secret/plan_keys.txt");
    excluded.state = FileState::Excluded;
    excluded.skip_reason = Some("excluded by policy".into());
    store
        .upsert_discovered(
            root.id,
            s.generation,
            &[
                file(&root, "plan_a.txt"),
                file(&root, "plan_b.txt"),
                excluded,
            ],
        )
        .expect("upsert");
    store
        .complete_scan(root.id, s.generation)
        .expect("complete");
    let s2 = store.begin_scan(root.id).expect("begin 2");
    store
        .upsert_discovered(root.id, s2.generation, &[file(&root, "plan_a.txt")])
        .expect("upsert");
    store
        .complete_scan(root.id, s2.generation)
        .expect("complete");

    let mut req = SearchRequest::new("plan");
    assert_eq!(names(&store, &req), vec!["plan_a.txt"]);
    req.filters.include_non_present = true;
    let hits = store.find(&req, &CancelToken::new()).expect("search").hits;
    let got: Vec<_> = hits
        .iter()
        .map(|h| (h.display_path.as_str(), h.state))
        .collect();
    assert_eq!(
        got,
        vec![
            ("plan_a.txt", FileState::Present),
            ("plan_b.txt", FileState::Missing)
        ],
        "excluded files never appear, even with include_non_present"
    );
}

#[test]
fn incomplete_index_is_reported() {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "r");
    let req = SearchRequest::new("anything");
    assert!(
        store
            .find(&req, &CancelToken::new())
            .expect("search")
            .index_incomplete
    );
    let s = store.begin_scan(root.id).expect("begin");
    assert!(
        store
            .find(&req, &CancelToken::new())
            .expect("search")
            .index_incomplete
    );
    store
        .complete_scan(root.id, s.generation)
        .expect("complete");
    assert!(
        !store
            .find(&req, &CancelToken::new())
            .expect("search")
            .index_incomplete
    );
}

#[test]
fn invalid_or_cancelled_requests_fail_cleanly() {
    let (store, _) = indexed(&["a.txt"]);
    let err = store
        .find(&SearchRequest::new("  "), &CancelToken::new())
        .expect_err("empty");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
    let cancel = CancelToken::new();
    cancel.cancel();
    let err = store
        .find(&SearchRequest::new("a"), &cancel)
        .expect_err("cancelled");
    assert_eq!(err.kind, ErrorKind::Cancelled);
}
