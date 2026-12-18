//! End-to-end tests of `LocalApp` over a synthetic folder tree.

use std::path::Path;
use std::time::{Duration, Instant};
use trantor_app::{AppCommands, BrowseOrder, BrowseRequest, FileCategory, LocalApp, LocalOptions};
use trantor_domain::{CancelToken, FileState, MatchKind, RootState, SearchRequest};

fn write(root: &Path, rel: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    std::fs::write(p, b"synthetic").expect("write");
}

fn tree() -> tempfile::TempDir {
    let d = tempfile::tempdir().expect("tempdir");
    for rel in [
        "finance/budget_final2.xlsx",
        "finance/budget_final.xlsx",
        "reports/pump_station.pdf",
        "notes/meeting.docx",
        "photos/site_visit_001.jpg",
        "videos/walkthrough.mp4",
        "misc/archive.zip",
        "node_modules/pkg/index.js",
        "vault.kdbx",
    ] {
        write(d.path(), rel);
    }
    d
}

fn app(data: &Path, background: bool) -> LocalApp {
    LocalApp::open_with(
        &data.join("trantor.sqlite3"),
        LocalOptions {
            background_indexer: background,
        },
    )
    .expect("open")
}

#[test]
fn add_scan_search_and_browse() {
    let files = tree();
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), false);
    let root = app.add_root(files.path()).expect("add");
    assert_eq!(root.state, RootState::NotScanned);
    assert!(
        app.search(&SearchRequest::new("budget"))
            .expect("search")
            .hits
            .is_empty()
    );

    let report = app
        .scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    assert!(report.summary.completed);
    assert_eq!(
        report.summary.discovered, 7,
        "node_modules and vault skipped"
    );
    // Documents are waiting for text extraction until a batch runs; the
    // synthetic Office/PDF files are not valid and end up "failed".
    assert!(
        app.search(&SearchRequest::new("budget_final2"))
            .expect("search")
            .index_incomplete
    );
    let batch =
        trantor_app::content::extract_batch(app.store(), &CancelToken::new(), &|| false, &|_| {})
            .expect("extract");
    assert_eq!((batch.extracted, batch.not_extracted), (0, 4));
    assert_eq!(app.index_health().expect("health").documents_unreadable, 4);

    let page = app
        .search(&SearchRequest::new("budget_final2"))
        .expect("search");
    assert_eq!(page.hits[0].file_name, "budget_final2.xlsx");
    assert_eq!(page.hits[0].match_kind, MatchKind::ExactFilename);
    assert!(!page.index_incomplete);
    assert!(
        app.search(&SearchRequest::new("index.js"))
            .expect("s")
            .hits
            .is_empty()
    );

    let c = app.category_counts(None).expect("counts");
    assert_eq!(
        (c.docs, c.sheets, c.pdfs, c.images, c.videos, c.others),
        (1, 2, 1, 1, 1, 1)
    );

    let others = app
        .list_files(&BrowseRequest {
            category: Some(FileCategory::Others),
            order: BrowseOrder::Name,
            ..BrowseRequest::default()
        })
        .expect("list");
    assert_eq!(others.total, 1);
    assert_eq!(others.files[0].file_name(), "archive.zip");

    let h = app.index_health().expect("health");
    assert_eq!(h.files_known, 7);
    assert_eq!(h.unscanned_roots, 0);
}

#[test]
fn deleted_file_becomes_missing_after_rescan() {
    let files = tree();
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), false);
    let root = app.add_root(files.path()).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    std::fs::remove_file(files.path().join("reports/pump_station.pdf")).expect("rm");
    let r = app
        .scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("rescan");
    assert_eq!(r.marked_missing, 1);
    assert!(
        app.search(&SearchRequest::new("pump"))
            .expect("s")
            .hits
            .is_empty()
    );
    let mut req = SearchRequest::new("pump");
    req.filters.include_non_present = true;
    assert_eq!(
        app.search(&req).expect("s").hits[0].state,
        FileState::Missing
    );
}

#[test]
fn unreachable_root_goes_offline_without_marking_missing() {
    let files = tree();
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), false);
    let moved = tempfile::tempdir().expect("moved");
    let root_path = moved.path().join("drive");
    std::fs::rename(files.path(), &root_path).expect("move");
    let root = app.add_root(&root_path).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    std::fs::rename(&root_path, moved.path().join("unplugged")).expect("unplug");
    let err = app
        .scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect_err("offline");
    assert_eq!(err.kind, trantor_domain::ErrorKind::Offline);
    assert_eq!(app.roots().expect("roots")[0].state, RootState::Offline);
    assert_eq!(
        trantor_domain::ports::FileRepository::coverage(app.store(), None)
            .expect("cov")
            .missing,
        0
    );
}

#[test]
fn cancelled_scan_stays_open_and_resumes() {
    let files = tree();
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), false);
    let root = app.add_root(files.path()).expect("add");
    let cancel = CancelToken::new();
    cancel.cancel();
    let r = app.scan_now(root.id, &cancel, &|_| {}).expect("scan");
    assert!(!r.summary.completed);
    assert_eq!(app.roots().expect("roots")[0].state, RootState::Idle);
    assert!(
        app.search(&SearchRequest::new("budget"))
            .expect("s")
            .index_incomplete
    );
    let r2 = app
        .scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("resume");
    assert!(r2.resumed && r2.summary.completed);
    assert_eq!(r2.generation, r.generation);
}

#[test]
fn overlapping_and_non_folder_roots_are_refused() {
    let files = tree();
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), false);
    app.add_root(files.path()).expect("add");
    assert!(app.add_root(&files.path().join("finance")).is_err());
    assert!(
        app.add_root(&files.path().join("finance/budget_final.xlsx"))
            .is_err()
    );
    assert!(app.add_root(&files.path().join("nope")).is_err());
}

fn wait_for(app: &LocalApp, what: impl Fn(&LocalApp) -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        if what(app) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn background_indexer_scans_requested_roots_and_respects_pause() {
    let files = tree();
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), true);
    app.pause_indexing().expect("pause");
    let root = app.add_root(files.path()).expect("add");
    app.request_rescan(root.id).expect("rescan");
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        app.index_health().expect("h").files_known,
        0,
        "paused: nothing scanned"
    );
    assert_eq!(app.index_health().expect("h").queued, 1);
    app.resume_indexing().expect("resume");
    assert!(wait_for(&app, |a| {
        a.index_health()
            .is_ok_and(|h| h.files_known == 7 && h.queued == 0 && h.scanning.is_none())
    }));
    // Document text is read after the scan, so completeness can lag a little.
    assert!(wait_for(&app, |a| a
        .index_health()
        .is_ok_and(|h| h.is_complete())));
}

#[test]
fn queued_scan_survives_restart() {
    let files = tree();
    let data = tempfile::tempdir().expect("data");
    {
        let app = app(data.path(), false);
        let root = app.add_root(files.path()).expect("add");
        app.request_rescan(root.id).expect("queue");
    }
    let app = app(data.path(), true);
    assert!(wait_for(&app, |a| {
        a.index_health()
            .is_ok_and(|h| h.files_known == 7 && h.queued == 0)
    }));
}

#[test]
fn removing_a_root_forgets_its_files_only() {
    let files = tree();
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), false);
    let root = app.add_root(files.path()).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    app.remove_root(root.id).expect("remove");
    assert!(app.roots().expect("roots").is_empty());
    assert_eq!(app.index_health().expect("h").files_known, 0);
    assert!(files.path().join("finance/budget_final.xlsx").exists());
}

#[test]
fn own_data_directory_is_never_indexed() {
    let files = tree();
    let data = files.path().join("TrantorData");
    let app = app(&data, false);
    let root = app.add_root(files.path()).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    assert!(
        app.search(&SearchRequest::new("sqlite3"))
            .expect("s")
            .hits
            .is_empty()
    );
}

#[test]
fn document_text_becomes_searchable_in_background() {
    let files = tempfile::tempdir().expect("files");
    std::fs::create_dir_all(files.path().join("ops")).expect("mkdir");
    std::fs::write(
        files.path().join("ops/minutes.txt"),
        "The board approved the reservoir upgrade budget.",
    )
    .expect("write");
    std::fs::write(files.path().join("ops/legacy.doc"), b"\xD0\xCF\x11\xE0old").expect("write");
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), true);
    let root = app.add_root(files.path()).expect("add");
    app.request_rescan(root.id).expect("rescan");

    let deadline = Instant::now() + Duration::from_secs(20);
    let page = loop {
        let page = app
            .search(&SearchRequest::new("reservoir upgrade"))
            .expect("search");
        if !page.hits.is_empty() || Instant::now() > deadline {
            break page;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(page.hits.len(), 1, "content hit expected");
    let hit = &page.hits[0];
    assert_eq!(hit.match_kind, MatchKind::Content);
    assert!(
        hit.excerpt
            .as_deref()
            .is_some_and(|e| e.contains("reservoir"))
    );
    let health = app.index_health().expect("health");
    assert_eq!(health.documents_indexed, 1);
    assert_eq!(health.documents_pending, 0);
}

#[cfg(feature = "semantic")]
#[test]
fn semantic_search_finds_meaning_with_own_model_folder() {
    use trantor_app::SemanticState;
    use trantor_domain::SearchMode;
    let model = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/tiny-embed-model");
    let files = tempfile::tempdir().expect("files");
    std::fs::write(
        files.path().join("night_report.txt"),
        "The reservoir pump lost pressure at night.",
    )
    .expect("write");
    std::fs::write(
        files.path().join("menu.txt"),
        "Cake and food for the party.",
    )
    .expect("write");
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), true);
    assert_eq!(app.semantic_status().state, SemanticState::Off);
    assert!(
        app.use_semantic_model_folder(files.path()).is_err(),
        "not a model"
    );
    app.use_semantic_model_folder(&model).expect("model");
    let root = app.add_root(files.path()).expect("add");
    app.request_rescan(root.id).expect("rescan");

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let s = app.semantic_status();
        if s.state == SemanticState::Ready && s.embedded >= 2 && s.pending == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "not ready: {s:?}");
        std::thread::sleep(Duration::from_millis(100));
    }
    // "water valve" shares no word with the report, but means the same.
    let mut req = SearchRequest::new("water valve");
    let page = app.search(&req).expect("hybrid");
    assert_eq!(page.mode_used, SearchMode::Hybrid);
    assert_eq!(
        page.hits.first().map(|h| h.file_name.as_str()),
        Some("night_report.txt")
    );
    assert_eq!(page.hits[0].match_kind, MatchKind::Semantic);
    assert!(page.hits.iter().all(|h| h.file_name != "menu.txt"));
    req.mode = SearchMode::Keyword;
    assert!(app.search(&req).expect("kw").hits.is_empty());

    // The search panel lists close matches by meaning on their own.
    use trantor_app::SearchSection;
    let o = app.search_overview("water valve", &[]).expect("overview");
    let meaning = o.section(SearchSection::Meaning).expect("meaning");
    assert!(meaning.unavailable.is_none());
    assert!(meaning.total() >= 1);
    let ranked = |query| {
        app.search_section(query, &[root.id], SearchSection::Meaning, None)
            .expect("semantic")
            .hits
            .into_iter()
            .map(|hit| (hit.file_id, hit.score))
            .collect::<Vec<_>>()
    };
    let lower = ranked("water valve");
    assert!(!lower.is_empty());
    assert_eq!(lower, ranked("WATER VALVE"));
    assert_eq!(lower, ranked("Water VaLvE"));

    app.disable_semantic().expect("off");
    assert_eq!(app.semantic_status().state, SemanticState::Off);
    req.mode = SearchMode::Hybrid;
    assert!(app.search(&req).expect("off").hits.is_empty());
}

#[cfg(feature = "semantic")]
#[test]
fn model_already_on_disk_is_used_without_asking() {
    use trantor_app::SemanticState;
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/tiny-embed-model");
    let data = tempfile::tempdir().expect("data");
    // Put a model where the built-in download would have left it.
    let model = trantor_embed::catalog::default_model();
    let dir = trantor_embed::download::model_dir(&data.path().join("models"), model);
    std::fs::create_dir_all(&dir).expect("dir");
    for f in [trantor_embed::MODEL_FILE, trantor_embed::TOKENIZER_FILE] {
        std::fs::copy(fixture.join(f), dir.join(f)).expect("copy");
    }
    let cfg = trantor_embed::ModelConfig::load_dir(&fixture).expect("cfg");
    std::fs::write(
        dir.join(trantor_embed::CONFIG_FILE),
        serde_json::to_string(&cfg).expect("json"),
    )
    .expect("write cfg");

    let wait_ready = |app: &LocalApp| {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let s = app.semantic_status();
            if s.state == SemanticState::Ready {
                assert!(!s.offer, "no download offer when the model is there");
                return;
            }
            assert!(Instant::now() < deadline, "not ready: {s:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    {
        let app = app(data.path(), true);
        wait_ready(&app);
        // Turning it off is remembered: the model on disk is not picked up
        // again on the next launch.
        app.disable_semantic().expect("off");
    }
    {
        let app = app(data.path(), true);
        let s = app.semantic_status();
        assert_eq!(s.state, SemanticState::Off);
        assert!(s.installed, "the model on disk is reported");
        assert!(!s.offer, "no download offer while the model is on disk");
        // Asking for the download again reuses the files on disk.
        app.download_semantic_model().expect("download");
        wait_ready(&app);
    }
    let app = app(data.path(), true);
    wait_ready(&app);
}

#[test]
fn paused_indexing_is_remembered_across_restarts() {
    let files = tree();
    let data = tempfile::tempdir().expect("data");
    {
        let app = app(data.path(), true);
        assert!(!app.is_paused());
        app.pause_indexing().expect("pause");
    }
    {
        let app = app(data.path(), true);
        assert!(app.is_paused(), "starts paused after a paused close");
        let root = app.add_root(files.path()).expect("add");
        app.request_rescan(root.id).expect("rescan");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(app.index_health().expect("h").files_known, 0);
        app.resume_indexing().expect("resume");
        assert!(wait_for(&app, |a| a
            .index_health()
            .is_ok_and(|h| h.files_known == 7)));
    }
    let app = app(data.path(), true);
    assert!(!app.is_paused(), "Resume is remembered too");
}

#[test]
fn search_overview_splits_names_text_and_types() {
    use trantor_app::SearchSection;
    let files = tempfile::tempdir().expect("files");
    for (rel, text) in [
        ("budget 2025.xlsx", "x"),
        ("budget plan.txt", "The budget plan for the year."),
        ("minutes.txt", "We went over the budget."),
        ("photo budget.jpg", "x"),
        ("other.txt", "Nothing here."),
    ] {
        std::fs::write(files.path().join(rel), text).expect("write");
    }
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), false);
    let root = app.add_root(files.path()).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    trantor_app::content::extract_batch(app.store(), &CancelToken::new(), &|| false, &|_| {})
        .expect("extract");

    for (query, expected) in [
        ("BUDGET plan for", 1),
        ("plan budget", 0),
        ("budget  plan", 0),
        ("budget.", 1),
        ("udget pl", 1),
    ] {
        let overview = app.search_overview(query, &[]).expect("overview");
        let card = overview.section(SearchSection::Content).expect("literal");
        assert_eq!(card.total(), expected, "{query}");
        let page = app
            .search_section(query, &[root.id], SearchSection::Content, None)
            .expect("tab");
        assert_eq!(page.total, Some(expected), "{query}");
        assert!(card.top.iter().all(|file| file.times == Some(1)));
    }
    let o = app.search_overview("budget", &[]).expect("overview");
    let names = o.section(SearchSection::Names).expect("names");
    assert_eq!(
        (names.counts.sheets, names.counts.docs, names.counts.images),
        (1, 1, 1)
    );
    let text = o.section(SearchSection::Content).expect("text");
    assert_eq!(text.counts.docs, 2, "name match also listed under text");
    assert_eq!(text.top.len(), 2, "best files shown on the card");
    assert!(text.top.iter().all(|t| t.times == Some(1)));
    assert!(names.top.iter().all(|t| t.times.is_none()));
    let meaning = o.section(SearchSection::Meaning).expect("meaning");
    assert!(meaning.unavailable.is_some(), "no model chosen");
    assert!(!o.index_incomplete);

    let docs = app
        .search_section(
            "budget",
            &[],
            SearchSection::Content,
            Some(FileCategory::Docs),
        )
        .expect("docs");
    let mut found: Vec<_> = docs.hits.iter().map(|h| h.file_name.as_str()).collect();
    found.sort_unstable();
    assert_eq!(found, ["budget plan.txt", "minutes.txt"]);
    assert!(docs.hits.iter().all(|h| h.excerpt.is_some()));
    let minutes = docs
        .hits
        .iter()
        .find(|h| h.file_name == "minutes.txt")
        .expect("minutes");
    let counted = app
        .exact_matches(minutes.file_id, "budget")
        .expect("count")
        .expect("has text");
    assert_eq!(counted.times(), 1);
    let images = app
        .search_section(
            "budget",
            &[],
            SearchSection::Names,
            Some(FileCategory::Images),
        )
        .expect("images");
    assert_eq!(images.hits.len(), 1);
    assert!(
        app.search_section("budget", &[], SearchSection::Meaning, None)
            .expect("meaning")
            .hits
            .is_empty()
    );
}

#[cfg(feature = "semantic")]
#[test]
fn search_by_meaning_loads_while_indexing_is_paused() {
    use trantor_app::SemanticState;
    let model = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/tiny-embed-model");
    let data = tempfile::tempdir().expect("data");
    {
        let app = app(data.path(), false);
        app.use_semantic_model_folder(&model).expect("model");
        app.pause_indexing().expect("pause");
    }
    let app = app(data.path(), true);
    assert!(app.is_paused());
    assert!(wait_for(&app, |a| a.semantic_status().state == SemanticState::Ready));
}

#[test]
fn programs_and_code_are_grouped_by_content_and_language() {
    use trantor_app::{BrowseRequest, SearchSection};
    let files = tempfile::tempdir().expect("files");
    // A renamed Windows program (synthetic header only), TypeScript and
    // Java code, a script without extension and a video named ".ts".
    let mut pe = vec![0u8; 256];
    pe[..2].copy_from_slice(b"MZ");
    pe[0x3C] = 0x80;
    pe[0x80..0x84].copy_from_slice(b"PE\0\0");
    let mut video = vec![0u8; 600];
    for i in [0, 188, 376] {
        video[i] = 0x47;
    }
    let entries: Vec<(&str, Vec<u8>)> = vec![
        ("budget tool.txt", pe),
        ("budget.ts", b"export const budget = 1;\n".to_vec()),
        ("Budget.java", b"public class Budget {}\n".to_vec()),
        (
            "budget-sync",
            b"#!/usr/bin/env python3\nprint('ok')\n".to_vec(),
        ),
        ("budget clip.ts", video),
        ("budget.docx", b"x".to_vec()),
    ];
    for (rel, bytes) in &entries {
        std::fs::write(files.path().join(rel), bytes).expect("write");
    }
    let data = tempfile::tempdir().expect("data");
    let app = app(data.path(), false);
    let root = app.add_root(files.path()).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    // Before the content check, names decide.
    let c = app.category_counts(None).expect("counts");
    assert_eq!((c.code, c.programs, c.docs), (3, 0, 2));
    let n = trantor_app::filetype::check_batch(app.store(), None, &|| false).expect("check");
    assert_eq!(n, 6);
    let c = app.category_counts(None).expect("counts");
    assert_eq!(
        (c.code, c.programs, c.videos, c.docs, c.others),
        (3, 1, 1, 1, 0),
        "program renamed .txt, script without extension, video named .ts"
    );
    assert_eq!(
        app.code_languages(None).expect("langs"),
        vec![
            ("Java".to_owned(), 1),
            ("Python".to_owned(), 1),
            ("TypeScript".to_owned(), 1)
        ]
    );
    let programs = app
        .list_files(&BrowseRequest {
            category: Some(FileCategory::Programs),
            ..BrowseRequest::default()
        })
        .expect("list");
    assert_eq!(programs.files.len(), 1);
    let id = programs.files[0].id;
    assert_eq!(
        app.detected_type(id).expect("detected"),
        Some(("a Windows program".to_owned(), false))
    );
    let o = app.search_overview("budget", &[]).expect("overview");
    let names = o.section(SearchSection::Names).expect("names");
    assert_eq!((names.counts.code, names.counts.programs), (3, 1));
    assert_eq!(names.languages.len(), 3);
    let status = app.file_type_status();
    assert_eq!(
        (status.checked, status.pending, status.by_signature),
        (6, 0, 3)
    );
    assert_ne!(
        status.magika,
        trantor_app::MagikaState::Ready,
        "the model is never downloaded by itself"
    );
}

#[test]
fn smart_filters_apply_to_both_cards_and_open_tabs() {
    use trantor_app::{SearchPlan, SearchSection, TextOptions};
    let files = tempfile::tempdir().expect("files");
    let data = tempfile::tempdir().expect("data");
    for name in ["Salaries.txt", "Salaries.md"] {
        std::fs::write(files.path().join(name), "Salaries\n   report").expect("write");
    }
    let app = app(data.path(), false);
    let root = app.add_root(files.path()).expect("root");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    trantor_app::content::extract_batch(app.store(), &CancelToken::new(), &|| false, &|_| {})
        .expect("extract");
    let plan = |query| {
        SearchPlan::parse(
            query,
            &[root.id],
            TextOptions {
                flexible_spaces: true,
                ..Default::default()
            },
            time::OffsetDateTime::now_utc(),
        )
    };
    let filtered = plan("Text files about Salaries modified today");
    let overview = app.planned_overview(&filtered).expect("cards");
    for section in [SearchSection::Names, SearchSection::Content] {
        assert_eq!(overview.section(section).expect("card").total(), 1);
        let page = app
            .planned_section(&filtered, section, Some(FileCategory::Docs))
            .expect("tab");
        assert_eq!(page.total, Some(1));
        assert_eq!(page.hits[0].file_name, "Salaries.txt");
    }
    assert_eq!(
        app.planned_overview(&plan("Text files modified yesterday"))
            .expect("date")
            .total(),
        0
    );
    assert_eq!(
        app.planned_overview(&plan("Text files"))
            .expect("type")
            .total(),
        1
    );
    let flexible = plan("Text files about Salaries report");
    let hit = app
        .planned_section(&flexible, SearchSection::Content, None)
        .expect("literal");
    assert_eq!(
        app.planned_matches(hit.hits[0].file_id, &flexible)
            .expect("count")
            .expect("text")
            .times(),
        1
    );
}

#[cfg(feature = "semantic")]
#[test]
fn installed_multilingual_fixture_finds_an_english_report_from_urdu() {
    // The tiny synthetic ONNX model has predefined water/valve vectors.
    // Alias its input vocabulary locally to exercise the multilingual path.
    let data = tempfile::tempdir().expect("data");
    let files = tempfile::tempdir().expect("files");
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/tiny-embed-model");
    let model = &trantor_embed::catalog::MULTILINGUAL_E5;
    let folder = trantor_embed::download::model_dir(&data.path().join("models"), model);
    std::fs::create_dir_all(&folder).expect("models");
    std::fs::copy(fixture.join("model.onnx"), folder.join("model.onnx")).expect("fixture");
    let tokens = std::fs::read_to_string(fixture.join("tokenizer.json"))
        .expect("tokens")
        .replace("\"water\"", "\"پانی\"")
        .replace("\"valve\"", "\"والو\"");
    std::fs::write(folder.join("tokenizer.json"), tokens).expect("write");
    let mut cfg = model.config();
    cfg.min_similarity = 0.3;
    std::fs::write(
        folder.join(trantor_embed::CONFIG_FILE),
        serde_json::to_vec(&cfg).expect("config"),
    )
    .expect("save");
    assert!(trantor_embed::download::is_installed(
        &data.path().join("models"),
        model
    ));
    std::fs::write(
        files.path().join("report.txt"),
        "The reservoir pump lost pressure at night.",
    )
    .expect("report");
    std::fs::write(
        files.path().join("menu.txt"),
        "Cake and food for the party.",
    )
    .expect("menu");
    let app = app(data.path(), false);
    let root = app.add_root(files.path()).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    trantor_app::content::extract_batch(app.store(), &CancelToken::new(), &|| false, &|_| {})
        .expect("extract");
    app.use_multilingual_model().expect("choose installed");
    assert_eq!(app.embed_now(&|_| {}).expect("embed"), 2);
    let result = app
        .search_section(
            "پانی والو",
            &[root.id],
            trantor_app::SearchSection::Meaning,
            None,
        )
        .expect("search");
    assert_eq!(result.hits[0].file_name, "report.txt");
}

#[test]
fn preview_preferences_and_literal_spans_survive_restart() {
    use trantor_app::preview::{Preferences, Request};
    let data = tempfile::tempdir().expect("data");
    let files = tempfile::tempdir().expect("files");
    std::fs::write(
        files.path().join("invoice.txt"),
        "Résumé\n  due, then RESUME due.",
    )
    .expect("file");
    let prefs = Preferences {
        auto_pdf: true,
        scans: true,
        ..Default::default()
    };
    let id = {
        let app = app(data.path(), false);
        assert!(!app.preview_settings().images && !app.preview_settings().scans);
        app.set_preview_settings(prefs).expect("settings");
        let root = app.add_root(files.path()).expect("root");
        app.scan_now(root.id, &CancelToken::new(), &|_| {})
            .expect("scan");
        trantor_app::content::extract_batch(app.store(), &CancelToken::new(), &|| false, &|_| {})
            .expect("extract");
        app.search(&SearchRequest::new("invoice"))
            .expect("search")
            .hits[0]
            .file_id
    };
    let app = app(data.path(), false);
    assert_eq!(app.preview_settings(), prefs);
    let out = app.preview_task(Request {
        file: id,
        query: "resume due".into(),
        options: trantor_app::TextOptions {
            ignore_accents: true,
            flexible_spaces: true,
            match_case: false,
        },
        page: None,
        overlay: false,
    })()
    .expect("preview");
    assert_eq!(out.total, 2);
    let p = &out.passages[0];
    assert_eq!(&p.text[p.ranges[0].clone()], "Résumé\n  due");
    assert_eq!(&p.text[p.ranges[1].clone()], "RESUME due");
}

#[cfg(all(windows, feature = "windows-documents"))]
#[test]
fn ocr_is_opt_in_and_pauses_and_does_not_retry_bad_images() {
    let data = tempfile::tempdir().expect("data");
    let files = tempfile::tempdir().expect("files");
    std::fs::write(files.path().join("bad.png"), b"bad image").expect("file");
    let app = app(data.path(), true);
    app.pause_indexing().expect("pause");
    let root = app.add_root(files.path()).expect("root");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    assert!(
        app.store()
            .next_ocr(false, true)
            .expect("pdf only")
            .is_none()
    );
    let file = app
        .store()
        .next_ocr(true, false)
        .expect("image")
        .expect("pending");
    app.set_preview_settings(trantor_app::preview::Preferences {
        images: true,
        ..Default::default()
    })
    .expect("enable");
    std::thread::sleep(Duration::from_millis(650));
    assert!(app.store().next_ocr(true, false).expect("paused").is_some());
    app.resume_indexing().expect("resume");
    let until = Instant::now() + Duration::from_secs(25);
    while app.store().next_ocr(true, false).expect("poll").is_some() {
        assert!(Instant::now() < until, "OCR never ran");
        std::thread::sleep(Duration::from_millis(100));
    }
    use trantor_domain::ports::FileRepository;
    assert!(matches!(
        app.store().file(file.id).expect("file").extractor,
        trantor_domain::ExtractorStatus::Failed(_)
    ));
    app.pause_indexing().expect("pause");
    app.retry_ocr().expect("retry");
    assert!(
        app.store()
            .next_ocr(true, false)
            .expect("pending")
            .is_some()
    );
}

#[cfg(all(windows, feature = "windows-documents"))]
#[test]
fn windows_ocr_indexes_screenshot_and_scanned_pdf() {
    // CI need not have English OCR installed. Opt in for the real-engine smoke test.
    if std::env::var_os("TRANTOR_TEST_WINDOWS_OCR").is_none() {
        return;
    }
    use lopdf::{Document, Stream, dictionary};
    use trantor_extract::native;
    fn document(pixels: Option<image::RgbImage>) -> Vec<u8> {
        let mut d = Document::with_version("1.5");
        let pages = d.new_object_id();
        let (resources, ops) = if let Some(pixels) = pixels {
            let img = d.add_object(Stream::new(
                dictionary! {
                    "Type"=>"XObject","Subtype"=>"Image","Width"=>pixels.width(),
                    "Height"=>pixels.height(),"ColorSpace"=>"DeviceRGB","BitsPerComponent"=>8
                },
                pixels.into_raw(),
            ));
            (
                dictionary! {"XObject"=>dictionary!{"Im1"=>img}},
                b"q 595 0 0 842 0 0 cm /Im1 Do Q".to_vec(),
            )
        } else {
            let font = d.add_object(
                dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"},
            );
            (
                dictionary! {"Font"=>dictionary!{"F1"=>font}},
                b"BT /F1 24 Tf 100 600 Td (Invoice number) Tj ET".to_vec(),
            )
        };
        let contents = d.add_object(Stream::new(dictionary! {}, ops));
        let page=d.add_object(dictionary!{"Type"=>"Page","Parent"=>pages,"Resources"=>resources,"Contents"=>contents,"MediaBox"=>vec![0.into(),0.into(),595.into(),842.into()]});
        d.objects.insert(
            pages,
            dictionary! {"Type"=>"Pages","Count"=>1,"Kids"=>vec![page.into()]}.into(),
        );
        let root = d.add_object(dictionary! {"Type"=>"Catalog","Pages"=>pages});
        d.trailer.set("Root", root);
        let mut bytes = vec![];
        d.save_to(&mut bytes).expect("serialize");
        bytes
    }
    let files = tempfile::tempdir().expect("root");
    let data = tempfile::tempdir().expect("data");
    let download = std::env::var_os("TRANTOR_TEST_PADDLE_DOWNLOAD").is_some();
    let paddle = std::env::var_os("TRANTOR_TEST_PADDLE_DIR");
    if let Some(source) = &paddle {
        let dir = data.path().join("models/pp-ocrv5-mobile-en");
        std::fs::create_dir_all(&dir).expect("model folder");
        for name in ["det.onnx", "rec.onnx", "inference.yml", "installed"] {
            std::fs::copy(Path::new(source).join(name), dir.join(name)).expect("model");
        }
    }
    let png = native::render(&native::pdf(&document(None)).expect("pdf"), 1).expect("render");
    let pixels = image::load_from_memory(&png).expect("decode").into_rgb8();
    std::fs::write(files.path().join("screen.png"), png).expect("screenshot");
    std::fs::write(files.path().join("scan.pdf"), document(Some(pixels))).expect("scan");
    let app = app(data.path(), true);
    #[cfg(feature = "semantic")]
    if download {
        use trantor_app::paddle::Status;
        assert!(matches!(app.paddle().status(), Status::Missing));
        app.paddle().download();
        let until = Instant::now() + Duration::from_secs(240);
        while matches!(app.paddle().status(), Status::Downloading(_)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(
            matches!(app.paddle().status(), Status::Ready),
            "{:?}",
            app.paddle().status()
        );
        assert!(
            data.path()
                .join("models/onnxruntime-win-x64-1.32.0/onnxruntime.dll")
                .is_file()
        );
    }
    let root = app.add_root(files.path()).expect("add");
    app.set_preview_settings(trantor_app::preview::Preferences {
        images: true,
        scans: true,
        paddle: download || paddle.is_some(),
        ..Default::default()
    })
    .expect("enable");
    app.request_rescan(root.id).expect("queue");
    let until = Instant::now() + Duration::from_secs(120);
    let hits = loop {
        let page = app
            .search_section(
                "invoice number",
                &[root.id],
                trantor_app::SearchSection::Content,
                None,
            )
            .expect("search");
        if page.hits.len() == 2 {
            break page.hits;
        }
        assert!(
            Instant::now() < until,
            "OCR not indexed: {:?}, {:?}",
            app.last_error(),
            page
        );
        std::thread::sleep(Duration::from_millis(250));
    };
    for hit in hits {
        assert_eq!(
            app.store()
                .content_info(hit.file_id)
                .expect("lookup")
                .expect("info")
                .extractor,
            if download || paddle.is_some() {
                "paddle-ocr-en"
            } else {
                "windows-ocr"
            }
        );
        let preview = app.preview_task(trantor_app::preview::Request {
            file: hit.file_id,
            query: "invoice number".into(),
            options: Default::default(),
            page: Some(1),
            overlay: true,
        })()
        .expect("preview");
        assert!(preview.image.is_some());
        if download || paddle.is_some() {
            assert!(!preview.boxes.is_empty());
        } else {
            assert_eq!(preview.boxes.len(), 2);
        }
    }
    assert!(app.store().next_ocr(true, true).expect("cache").is_none());
    use trantor_domain::ports::FileRepository;
    let path = files.path().join("screen.png");
    let old = app
        .store()
        .file_by_path(&path)
        .expect("read")
        .expect("entry");
    std::fs::write(path, b"changed").expect("change file");
    let result = app.preview_task(trantor_app::preview::Request {
        file: old.id,
        query: String::new(),
        options: Default::default(),
        page: Some(1),
        overlay: false,
    })();
    assert!(result.expect_err("stale file").contains("changed"));
}
