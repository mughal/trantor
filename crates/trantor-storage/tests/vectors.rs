//! Vector namespaces, embedding storage and filtered semantic search.

mod common;

use common::{add_root, file};
use trantor_domain::{
    CancelToken, ChunkId, ChunkRecord, ErrorKind, FileId, FileRecord, Provenance, ScanRoot,
    SearchRequest,
};
use trantor_storage::{
    ContentMeta, FileRepository, NewExtraction, RootRepository, Store, vectors_available,
};

fn scanned(store: &Store, name: &str, files: &[&str]) -> ScanRoot {
    let root = add_root(store, name);
    let s = store.begin_scan(root.id).expect("begin");
    let batch: Vec<_> = files.iter().map(|n| file(&root, n)).collect();
    store
        .upsert_discovered(root.id, s.generation, &batch)
        .expect("upsert");
    store
        .complete_scan(root.id, s.generation)
        .expect("complete");
    root
}

fn record(store: &Store, root: &ScanRoot, rel: &str) -> FileRecord {
    let mut p = root.path.clone();
    p.extend(rel.split('/'));
    store.file_by_path(&p).expect("lookup").expect("exists")
}

fn extract(store: &Store, f: &FileRecord, texts: &[&str]) {
    let chunks = texts
        .iter()
        .enumerate()
        .map(|(i, t)| ChunkRecord {
            id: ChunkId(0),
            file_id: FileId(0),
            extraction_version: 1,
            ordinal: i as u32,
            text: (*t).into(),
            provenance: Provenance {
                page: Some(i as u32 + 1),
                ..Provenance::default()
            },
        })
        .collect();
    store
        .save_extraction(
            f,
            &NewExtraction {
                content_hash: [1; 32],
                extractor: "text".into(),
                extractor_version: 1,
                chunker_version: 1,
                warnings: vec![],
                meta: ContentMeta::default(),
                chunks,
            },
        )
        .expect("save");
}

/// A toy 3-d "model": water words point along x, party words along y.
fn toy(text: &str) -> Vec<f32> {
    let w = ["pump", "pressure", "reservoir", "valve"]
        .iter()
        .filter(|k| text.contains(*k))
        .count() as f32;
    let p = ["cake", "picnic", "party"]
        .iter()
        .filter(|k| text.contains(*k))
        .count() as f32;
    let v = [w, p, 0.1];
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    v.iter().map(|x| x / n).collect()
}

fn embed_all(store: &Store, ns: trantor_storage::NamespaceId) {
    loop {
        let todo = store.chunks_to_embed(ns, 2).expect("todo");
        if todo.is_empty() {
            break;
        }
        let items: Vec<_> = todo.into_iter().map(|(h, t)| (h, toy(&t))).collect();
        store.save_chunk_embeddings(ns, &items).expect("save");
    }
}

#[test]
fn semantic_search_ranks_by_meaning_and_applies_filters() {
    if !vectors_available() {
        return;
    }
    let store = Store::open_in_memory().expect("store");
    assert!(
        store
            .vec_version()
            .expect("v")
            .is_some_and(|v| v.starts_with('v'))
    );
    let a = scanned(&store, "a", &["ops.txt", "fun.txt", "copy.txt"]);
    let b = scanned(&store, "b", &["secret.txt"]);
    extract(
        &store,
        &record(&store, &a, "ops.txt"),
        &["intro", "the pump lost pressure"],
    );
    extract(
        &store,
        &record(&store, &a, "fun.txt"),
        &["cake at the picnic party"],
    );
    // Same text as ops chunk: shares one vector.
    extract(
        &store,
        &record(&store, &a, "copy.txt"),
        &["the pump lost pressure"],
    );
    extract(
        &store,
        &record(&store, &b, "secret.txt"),
        &["reservoir valve pump"],
    );

    let ns = store.text_namespace("toy", "1", 3).expect("ns");
    assert_eq!(store.text_namespace("toy", "1", 3).expect("again"), ns);
    let err = store.text_namespace("toy", "1", 4).expect_err("dim");
    assert_eq!(err.kind, ErrorKind::Config);

    assert_eq!(store.embedding_counts(ns).expect("c").pending, 4);
    embed_all(&store, ns);
    let c = store.embedding_counts(ns).expect("c");
    assert_eq!((c.embedded, c.pending), (4, 0));

    let q = toy("water pump");
    let req = SearchRequest::new("water pump");
    let hits = store
        .semantic_search(ns, &q, &req, 10, 0.5, &CancelToken::new())
        .expect("search");
    let names: Vec<_> = hits.iter().map(|h| h.file_name.as_str()).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    assert!(!names.contains(&"fun.txt"), "below similarity floor");
    assert!(hits[0].similarity > 0.9);
    let ops = hits.iter().find(|h| h.file_name == "ops.txt").expect("ops");
    assert_eq!(ops.provenance.page, Some(2));
    assert_eq!(ops.excerpt, "the pump lost pressure");

    // Root filter: only root a.
    let mut req_a = req.clone();
    req_a.filters.roots = vec![a.id];
    let hits = store
        .semantic_search(ns, &q, &req_a, 10, 0.5, &CancelToken::new())
        .expect("search");
    assert!(hits.iter().all(|h| h.file.root_id == a.id));
    assert_eq!(hits.len(), 2);

    // Forgetting a root removes its files from semantic results too.
    store.forget_root(b.id).expect("forget");
    let hits = store
        .semantic_search(ns, &q, &req, 10, 0.5, &CancelToken::new())
        .expect("search");
    assert!(hits.iter().all(|h| h.file_name != "secret.txt"));
    assert_eq!(store.delete_unreferenced_embeddings(ns).expect("gc"), 1);
}

#[test]
fn settings_round_trip() {
    let store = Store::open_in_memory().expect("store");
    assert_eq!(store.setting("semantic.model").expect("get"), None);
    store
        .set_setting("semantic.model", Some("{\"x\":1}"))
        .expect("set");
    store
        .set_setting("semantic.model", Some("{\"x\":2}"))
        .expect("set");
    assert_eq!(
        store.setting("semantic.model").expect("get").as_deref(),
        Some("{\"x\":2}")
    );
    store.set_setting("semantic.model", None).expect("del");
    assert_eq!(store.setting("semantic.model").expect("get"), None);
}
