//! Filename search latency on 100k synthetic files (ADR-0002 verification:
//! p95 <= 300 ms). Ignored by default; run with
//! `cargo test -p trantor-storage --release --test perf -- --ignored --nocapture`.

mod common;

use common::{add_root, file};
use std::time::{Duration, Instant};
use trantor_domain::{CancelToken, SearchRequest};
use trantor_storage::{FileRepository, RootRepository, SearchRepository, Store};

#[test]
#[ignore = "benchmark"]
fn filename_search_100k_p95() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(&dir.path().join("perf.sqlite3")).expect("open");
    let root = add_root(&store, "bench");
    let s = store.begin_scan(root.id).expect("begin");
    let words = [
        "budget", "report", "scada", "pump", "invoice", "draft", "final", "notes",
    ];
    let exts = ["xlsx", "pdf", "docx", "txt", "md"];
    let started = Instant::now();
    for batch in 0..200 {
        let files: Vec<_> = (0..500)
            .map(|i| {
                let n = batch * 500 + i;
                file(
                    &root,
                    &format!(
                        "{}/{}/{}_{}_{n}.{}",
                        words[n % 8],
                        words[(n / 8) % 8],
                        words[(n / 64) % 8],
                        words[(n / 3) % 8],
                        exts[n % 5]
                    ),
                )
            })
            .collect();
        store
            .upsert_discovered(root.id, s.generation, &files)
            .expect("batch");
    }
    store
        .complete_scan(root.id, s.generation)
        .expect("complete");
    println!("indexed 100k files in {:?}", started.elapsed());

    let queries = [
        "budget",
        "final_99",
        "pdf",
        "scada pump",
        "q",
        "invoice_draft",
        "nomatch",
        "_123",
    ];
    let mut times: Vec<Duration> = Vec::new();
    for _ in 0..10 {
        for q in queries {
            let t = Instant::now();
            store
                .find(&SearchRequest::new(q), &CancelToken::new())
                .expect("search");
            times.push(t.elapsed());
        }
    }
    times.sort();
    let p95 = times[times.len() * 95 / 100];
    println!(
        "filename search p50 {:?} p95 {:?} max {:?}",
        times[times.len() / 2],
        p95,
        times[times.len() - 1]
    );
    assert!(p95 <= Duration::from_millis(300), "p95 {p95:?} over 300 ms");
}
