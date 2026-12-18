//! Content index: storing extractions, content search, staleness and
//! exclusion rules (Phase 2). All data is synthetic.

mod common;

use common::{add_root, file};
use trantor_domain::{
    CancelToken, ChunkId, ChunkRecord, ExtractorStatus, FileId, FileRecord, FileState, MatchKind,
    Provenance, ScanRoot, SearchMode, SearchRequest,
};
use trantor_storage::{
    ContentMeta, ExtractOutcome, FileRepository, HitSource, NewExtraction, RootRepository,
    SearchRepository, Store,
};

const EXTS: &[&str] = &["txt", "pdf", "docx", "xlsx"];

fn scanned(names: &[&str]) -> (Store, ScanRoot) {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "docs");
    rescan(&store, &root, names, 1_000);
    (store, root)
}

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

fn chunk(ordinal: u32, text: &str, page: Option<u32>) -> ChunkRecord {
    ChunkRecord {
        id: ChunkId(0),
        file_id: FileId(0),
        extraction_version: 1,
        ordinal,
        text: text.into(),
        provenance: Provenance {
            byte_start: 0,
            byte_end: text.len() as u64,
            page,
            ..Provenance::default()
        },
    }
}

fn extraction(chunks: Vec<ChunkRecord>) -> NewExtraction {
    NewExtraction {
        content_hash: [7; 32],
        extractor: "pdf".into(),
        extractor_version: 1,
        chunker_version: 1,
        warnings: vec![],
        meta: ContentMeta {
            pages: Some(2),
            words: 12,
            ..ContentMeta::default()
        },
        chunks,
    }
}

fn record(store: &Store, root: &ScanRoot, rel: &str) -> FileRecord {
    let mut p = root.path.clone();
    p.extend(rel.split('/'));
    store.file_by_path(&p).expect("lookup").expect("exists")
}

fn search(store: &Store, q: &str) -> Vec<(String, MatchKind, Option<String>, Option<u32>)> {
    store
        .find(&SearchRequest::new(q), &CancelToken::new())
        .expect("search")
        .hits
        .into_iter()
        .map(|h| {
            (
                h.display_path,
                h.match_kind,
                h.excerpt,
                h.provenance.and_then(|p| p.page),
            )
        })
        .collect()
}

#[test]
fn pending_list_follows_type_and_eligibility() {
    let (store, root) = scanned(&["a/report.pdf", "a/photo.jpg", "a/notes.txt"]);
    let pending = store.pending_extraction(EXTS, 10).expect("pending");
    let mut names: Vec<_> = pending.iter().map(|f| f.display_path.clone()).collect();
    names.sort();
    assert_eq!(names, vec!["a/notes.txt", "a/report.pdf"]);
    let f = record(&store, &root, "a/report.pdf");
    assert!(
        store
            .save_extraction(&f, &extraction(vec![chunk(0, "x", None)]))
            .expect("save")
    );
    assert_eq!(
        store.pending_extraction(EXTS, 10).expect("pending").len(),
        1
    );
    let c = store.content_counts(EXTS).expect("counts");
    assert_eq!((c.pending, c.extracted, c.chunks), (1, 1, 1));
}

#[test]
fn content_search_returns_excerpt_page_and_ranks_below_names() {
    let (store, root) = scanned(&["ops/q3.pdf", "ops/telemetry plan.txt", "ops/other.txt"]);
    let f = record(&store, &root, "ops/q3.pdf");
    store
        .save_extraction(
            &f,
            &extraction(vec![
                chunk(0, "Introduction to the quarterly review.", Some(1)),
                chunk(
                    1,
                    "Pump station telemetry showed pressure drops at night.",
                    Some(2),
                ),
            ]),
        )
        .expect("save");
    let hits = search(&store, "telemetry");
    assert_eq!(hits[0].0, "ops/telemetry plan.txt");
    assert_eq!(hits[0].1, MatchKind::Filename);
    assert_eq!(hits[1].0, "ops/q3.pdf");
    assert_eq!(hits[1].1, MatchKind::Content);
    assert_eq!(hits[1].3, Some(2));
    assert!(
        hits[1]
            .2
            .as_deref()
            .is_some_and(|e| e.contains("telemetry"))
    );
    assert_eq!(hits.len(), 2);

    // Prefix on the last word, accents folded, all words required.
    assert_eq!(search(&store, "pump teleme").len(), 1);
    assert_eq!(search(&store, "PRÉSSURE").len(), 1);
    assert!(search(&store, "pump unicorn").is_empty());
    // FTS syntax is treated as text, never as an operator.
    assert!(search(&store, "pump OR \"NEAR(").is_empty());

    // Filename mode ignores content.
    let mut req = SearchRequest::new("pressure");
    req.mode = SearchMode::Filename;
    assert!(
        store
            .find(&req, &CancelToken::new())
            .expect("find")
            .hits
            .is_empty()
    );

    let info = store.content_info(f.id).expect("info").expect("some");
    assert_eq!((info.meta.pages, info.chunks), (Some(2), 2));
    assert_eq!(store.file_chunks(f.id).expect("chunks").len(), 2);
}

#[test]
fn sources_are_searched_separately_with_counts_per_extension() {
    let (store, root) = scanned(&[
        "budget 2024.xlsx",
        "budget notes.txt",
        "minutes.docx",
        "misc/budget.zz",
        "photo.jpg",
    ]);
    // The text file matches by name AND content; minutes.docx by content.
    for (rel, text) in [
        ("budget notes.txt", "The budget was approved."),
        ("minutes.docx", "We discussed the budget overrun."),
    ] {
        let f = record(&store, &root, rel);
        store
            .save_extraction(&f, &extraction(vec![chunk(0, text, None)]))
            .expect("save");
    }
    let req = SearchRequest::new("budget");
    let cancel = CancelToken::new();
    let names = store
        .find_from(&req, HitSource::Names, &[], &cancel)
        .expect("names");
    assert_eq!(names.total, Some(3));
    assert!(
        names
            .hits
            .iter()
            .all(|h| h.match_kind != MatchKind::Content)
    );
    let content = store
        .find_from(&req, HitSource::Content, &[], &cancel)
        .expect("content");
    let mut found: Vec<_> = content.hits.iter().map(|h| h.file_name.clone()).collect();
    found.sort();
    assert_eq!(
        found,
        ["budget notes.txt", "minutes.docx"],
        "name match kept"
    );
    assert!(content.hits.iter().all(|h| h.excerpt.is_some()));

    let counts = store
        .count_by_extension(&req, HitSource::Names)
        .expect("counts");
    assert_eq!(
        counts,
        [
            (Some("txt".into()), 1),
            (Some("xlsx".into()), 1),
            (Some("zz".into()), 1)
        ]
    );
    // Excluding known extensions leaves the "other" file only.
    let other = store
        .find_from(
            &req,
            HitSource::Names,
            &["txt".into(), "xlsx".into()],
            &cancel,
        )
        .expect("other");
    assert_eq!(other.hits.len(), 1);
    assert_eq!(other.hits[0].file_name, "budget.zz");
    // A query without a word has no content hits.
    let dots = SearchRequest::new("..");
    assert_eq!(
        store
            .find_from(&dots, HitSource::Content, &[], &cancel)
            .expect("dots")
            .total,
        Some(0)
    );
}

#[test]
fn changed_file_drops_stale_text_and_requeues() {
    let (store, root) = scanned(&["doc.txt"]);
    let f = record(&store, &root, "doc.txt");
    store
        .save_extraction(&f, &extraction(vec![chunk(0, "secret old wording", None)]))
        .expect("save");
    assert_eq!(search(&store, "wording").len(), 1);
    rescan(&store, &root, &["doc.txt"], 2_000);
    assert!(search(&store, "wording").is_empty());
    let f2 = record(&store, &root, "doc.txt");
    assert_eq!(f2.extractor, ExtractorStatus::Pending);
    // A save based on the old metadata is refused.
    assert!(
        !store
            .save_extraction(&f, &extraction(vec![chunk(0, "stale", None)]))
            .expect("save")
    );
    assert!(search(&store, "stale").is_empty());
}

#[test]
fn excluded_and_removed_roots_leave_no_content() {
    let (store, root) = scanned(&["x.txt"]);
    let f = record(&store, &root, "x.txt");
    store
        .save_extraction(&f, &extraction(vec![chunk(0, "zebra crossing", None)]))
        .expect("save");
    let s = store.begin_scan(root.id).expect("begin");
    let mut ex = file(&root, "x.txt");
    ex.state = FileState::Excluded;
    ex.skip_reason = Some("excluded".into());
    store
        .upsert_discovered(root.id, s.generation, &[ex])
        .expect("upsert");
    assert!(search(&store, "zebra").is_empty());
    assert_eq!(store.content_counts(EXTS).expect("c").chunks, 0);

    let (store, root) = scanned(&["y.txt"]);
    let f = record(&store, &root, "y.txt");
    store
        .save_extraction(&f, &extraction(vec![chunk(0, "giraffe", None)]))
        .expect("save");
    store.forget_root(root.id).expect("forget");
    assert!(search(&store, "giraffe").is_empty());
    assert_eq!(store.content_counts(EXTS).expect("c").chunks, 0);
}

#[test]
fn failures_are_recorded_not_retried() {
    let (store, root) = scanned(&["locked.docx"]);
    let f = record(&store, &root, "locked.docx");
    assert!(
        store
            .mark_extraction(&f, ExtractOutcome::Encrypted, "password-protected document")
            .expect("mark")
    );
    assert_eq!(
        record(&store, &root, "locked.docx").extractor,
        ExtractorStatus::Encrypted
    );
    assert!(store.pending_extraction(EXTS, 10).expect("p").is_empty());
    assert_eq!(store.requeue_extraction(EXTS).expect("rq"), 1);
    assert_eq!(store.pending_extraction(EXTS, 10).expect("p").len(), 1);
}

#[test]
fn integrity_check_covers_content_index() {
    let (store, root) = scanned(&["a.txt"]);
    let f = record(&store, &root, "a.txt");
    store
        .save_extraction(&f, &extraction(vec![chunk(0, "hello", None)]))
        .expect("save");
    store.integrity_check().expect("ok");
}

#[test]
fn pending_documents_mark_content_results_incomplete() {
    let (store, root) = scanned(&["a.txt"]);
    let page = store
        .find(&SearchRequest::new("a"), &CancelToken::new())
        .expect("find");
    assert!(page.index_incomplete);
    assert_eq!(page.mode_used, SearchMode::Keyword);
    let f = record(&store, &root, "a.txt");
    store
        .save_extraction(&f, &extraction(vec![chunk(0, "alpha", None)]))
        .expect("save");
    let page = store
        .find(&SearchRequest::new("a"), &CancelToken::new())
        .expect("find");
    assert!(!page.index_incomplete);
}

#[test]
fn literal_strings_keep_symbols_and_rank_by_count() {
    let (store, root) = scanned(&["one.txt", "two.md", "other.txt"]);
    for (name, text) in [
        ("one.txt", "C++_100% [Été]"),
        ("two.md", "C++_100% [ÉTÉ] then c++_100% [été]"),
        ("other.txt", "C 100 été"),
    ] {
        let file = record(&store, &root, name);
        store
            .save_extraction(&file, &extraction(vec![chunk(0, text, Some(3))]))
            .expect("save");
    }
    let cancel = CancelToken::new();
    let mut req = SearchRequest::new("c++_100% [été]");
    req.limit = 1;
    let found = store.find_literal(&req, &[], &cancel).expect("literal");
    assert_eq!(found.page.total, Some(2));
    assert_eq!(found.extensions.len(), 2);
    let first = &found.page.hits[0];
    assert_eq!(first.file_name, "two.md");
    assert!(first.excerpt.as_deref().expect("excerpt").contains("[ÉTÉ]"));
    assert_eq!(first.provenance.as_ref().expect("location").page, Some(3));
    req.offset = 1;
    assert_eq!(
        store
            .find_literal(&req, &[], &cancel)
            .expect("page")
            .page
            .hits[0]
            .file_name,
        "one.txt"
    );
    let symbols = SearchRequest::new("++_");
    assert_eq!(
        store
            .find_literal(&symbols, &["md".into()], &cancel)
            .expect("symbols")
            .page
            .total,
        Some(1)
    );
    cancel.cancel();
    assert!(store.find_literal(&req, &[], &cancel).is_err());
}

#[test]
fn literal_case_folding_preserves_original_text_and_accents() {
    let (store, root) = scanned(&["street.txt"]);
    let file = record(&store, &root, "street.txt");
    let text = "Die Straße, die STRASSE. An oﬃce. ΟΣ ςσ café.";
    store
        .save_extraction(&file, &extraction(vec![chunk(0, text, Some(7))]))
        .expect("save");
    for (query, expected) in [
        ("DIE STRASSE", 2),
        ("die Straße", 2),
        ("an OFFICE", 1),
        ("οσ ΣΣ", 1),
        ("CAFÉ", 1),
        ("cafe", 0),
        ("die-Strasse", 0),
    ] {
        let result = store
            .find_literal(&SearchRequest::new(query), &[], &CancelToken::new())
            .expect("search");
        assert_eq!(
            result.occurrences.get(&file.id).copied().unwrap_or(0),
            expected,
            "{query}"
        );
        if expected > 0 {
            let excerpt = result.page.hits[0].excerpt.as_deref().expect("excerpt");
            assert!(text.contains(excerpt));
        }
    }
}

#[test]
fn relaxed_matches_stay_scoped_and_leave_literals_unchanged() {
    use trantor_storage::TextOptions;
    let (store, root) = scanned(&["Résumé.txt"]);
    let file = record(&store, &root, "Résumé.txt");
    let other = add_root(&store, "elsewhere");
    let body = "Résumé\r\n  of\tReceipts. receipt reçu";
    store
        .save_extraction(&file, &extraction(vec![chunk(0, body, None)]))
        .expect("save");
    let cancel = CancelToken::new();
    let mut req = SearchRequest::new("reciept");
    let mut opts = TextOptions::default();
    assert_eq!(
        store
            .spelling_hint(&req, opts, &cancel)
            .expect("hint")
            .as_deref(),
        Some("receipt")
    );
    req.filters.roots = vec![other.id];
    assert!(
        store
            .spelling_hint(&req, opts, &cancel)
            .expect("scope")
            .is_none()
    );
    req.filters.roots = vec![root.id];
    req.query = "resume".into();
    assert!(
        store
            .find_literal(&req, &[], &cancel)
            .expect("strict")
            .page
            .hits
            .is_empty()
    );
    opts.ignore_accents = true;
    assert_eq!(
        store
            .find_from_with(&req, HitSource::Names, &[], &cancel, opts)
            .expect("names")
            .hits
            .len(),
        1
    );
    req.query = "resume of receipts".into();
    opts.flexible_spaces = true;
    let hit = store
        .find_literal_with(&req, &[], &cancel, opts)
        .expect("flex");
    assert_eq!(hit.page.hits[0].excerpt.as_deref(), Some(body));
    opts.match_case = true;
    assert!(
        store
            .find_literal_with(&req, &[], &cancel, opts)
            .expect("case")
            .page
            .hits
            .is_empty()
    );
    req.query = "Resume".into();
    assert_eq!(
        store
            .find_from_with(&req, HitSource::Names, &[], &cancel, opts)
            .expect("capital")
            .hits
            .len(),
        1
    );
    req.query = "resume".into();
    assert!(
        store
            .find_from_with(&req, HitSource::Names, &[], &cancel, opts)
            .expect("lower")
            .hits
            .is_empty()
    );
}
