//! AI summaries: work list, staleness on change, search and exclusion.
//! All data is synthetic.

mod common;

use common::{add_root, file};
use trantor_domain::{
    ChunkId, ChunkRecord, FileId, FileRecord, MatchKind, Provenance, ScanRoot, SearchRequest,
};
use trantor_storage::{
    ContentMeta, FileRepository, NewExtraction, RootRepository, Store, SummaryOutcome, SummaryScope,
};

const SCOPE: SummaryScope<'static> = SummaryScope {
    documents: &["txt", "pdf"],
    images: &["jpg"],
    max_image_bytes: 5_000,
};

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

fn record(store: &Store, root: &ScanRoot, rel: &str) -> FileRecord {
    let mut p = root.path.clone();
    p.extend(rel.split('/'));
    store.file_by_path(&p).expect("lookup").expect("exists")
}

fn extract(store: &Store, f: &FileRecord, text: &str) {
    let run = NewExtraction {
        content_hash: [3; 32],
        extractor: "text".into(),
        extractor_version: 1,
        chunker_version: 1,
        warnings: vec![],
        meta: ContentMeta::default(),
        chunks: vec![ChunkRecord {
            id: ChunkId(0),
            file_id: FileId(0),
            extraction_version: 1,
            ordinal: 0,
            text: text.into(),
            provenance: Provenance::default(),
        }],
    };
    assert!(store.save_extraction(f, &run).expect("save"));
}

fn setup() -> (Store, ScanRoot) {
    let store = Store::open_in_memory().expect("store");
    let root = add_root(&store, "docs");
    rescan(
        &store,
        &root,
        &["a/report.txt", "a/plan.pdf", "a/photo.jpg", "a/song.mp3"],
        1_000,
    );
    (store, root)
}

#[test]
fn work_list_needs_extracted_text_or_a_small_picture() {
    let (store, root) = setup();
    let names = |s: &Store| {
        let mut v: Vec<_> = s
            .pending_summaries(&SCOPE, 10)
            .expect("pending")
            .into_iter()
            .map(|f| f.display_path)
            .collect();
        v.sort();
        v
    };
    assert_eq!(names(&store), vec!["a/photo.jpg"]);
    extract(
        &store,
        &record(&store, &root, "a/report.txt"),
        "Pump pressure fell.",
    );
    assert_eq!(names(&store), vec!["a/photo.jpg", "a/report.txt"]);
    let c = store.summary_counts(&SCOPE).expect("counts");
    assert_eq!((c.done, c.failed, c.pending), (0, 0, 2));

    let no_pictures = SummaryScope {
        images: &[],
        ..SCOPE
    };
    assert_eq!(
        store.pending_summaries(&no_pictures, 10).expect("p").len(),
        1
    );
    let small = SummaryScope {
        max_image_bytes: 10,
        ..SCOPE
    };
    assert_eq!(store.pending_summaries(&small, 10).expect("p").len(), 1);
}

#[test]
fn saved_summary_is_searchable_and_redone_when_the_file_changes() {
    let (store, root) = setup();
    let f = record(&store, &root, "a/report.txt");
    extract(&store, &f, "Pump pressure fell.");
    assert!(
        store
            .save_summary(
                &f,
                &SummaryOutcome::Done("Reservoir pump incident report from March.".into()),
                "m",
                "h"
            )
            .expect("save")
    );
    let pic = record(&store, &root, "a/photo.jpg");
    store
        .save_summary(
            &pic,
            &SummaryOutcome::Failed("no pictures".into()),
            "m",
            "h",
        )
        .expect("save");
    let c = store.summary_counts(&SCOPE).expect("counts");
    assert_eq!((c.done, c.failed, c.pending), (1, 1, 0));

    let hits = store
        .search_summaries(&SearchRequest::new("reservoir incident"), false, 10)
        .expect("search");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].match_kind, MatchKind::Summary);
    assert!(
        hits[0]
            .excerpt
            .as_deref()
            .is_some_and(|e| e.contains("Reservoir"))
    );
    assert!(
        store
            .search_summaries(&SearchRequest::new("reservoir giraffe"), false, 10)
            .expect("search")
            .is_empty()
    );
    assert_eq!(
        store
            .search_summaries(&SearchRequest::new("reservoir giraffe"), true, 10)
            .expect("search")
            .len(),
        1
    );
    let s = store.summary(f.id).expect("get").expect("stored");
    assert!(s.current);

    // Changed on disk: the old summary no longer counts and is not found.
    rescan(
        &store,
        &root,
        &["a/report.txt", "a/plan.pdf", "a/photo.jpg"],
        2_000,
    );
    let s = store.summary(f.id).expect("get");
    assert!(s.is_none_or(|s| !s.current));
    assert!(
        store
            .search_summaries(&SearchRequest::new("reservoir"), false, 10)
            .expect("search")
            .is_empty()
    );
    // A summary of the old bytes is refused.
    assert!(
        !store
            .save_summary(&f, &SummaryOutcome::Done("stale".into()), "m", "h")
            .expect("save")
    );

    assert_eq!(store.retry_failed_summaries().expect("retry"), 1);
}

#[test]
fn chunk_retrieval_matches_any_word() {
    let (store, root) = setup();
    extract(
        &store,
        &record(&store, &root, "a/report.txt"),
        "The reservoir pump lost pressure overnight.",
    );
    extract(
        &store,
        &record(&store, &root, "a/plan.pdf"),
        "Budget for next year.",
    );
    let m = store
        .match_chunks_any(&SearchRequest::new("why did the pump fail"), 5)
        .expect("chunks");
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].file_name, "report.txt");
    assert!(m[0].text.contains("lost pressure"));
    let (text, _) = store
        .chunk_text(m[0].chunk_id)
        .expect("chunk")
        .expect("exists");
    assert_eq!(text, m[0].text);
}
