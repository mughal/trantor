//! Scanner behaviour on synthetic folder trees (ADR-0007 verification list).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use trantor_domain::ports::{DiscoverySink, FileEnumerator, FileRepository, RootRepository};
use trantor_domain::{
    CancelToken, DiscoveredFile, ErrorKind, FileState, NewRoot, RootId, RootKind, RootPolicy,
    RootState, ScanRoot, TrantorResult,
};
#[cfg(unix)]
use trantor_domain::{HiddenFilePolicy, SymlinkPolicy};
use trantor_fs::{ScanOptions, ScanOutcome, Scanner, reasons};
use trantor_storage::Store;

/// Collects batches in memory.
#[derive(Default)]
struct Collect {
    batches: Mutex<Vec<Vec<DiscoveredFile>>>,
}

impl DiscoverySink for Collect {
    fn accept_batch(&self, batch: Vec<DiscoveredFile>) -> TrantorResult<()> {
        self.batches.lock().expect("lock").push(batch);
        Ok(())
    }
}

impl Collect {
    fn files(&self) -> Vec<DiscoveredFile> {
        self.batches.lock().expect("lock").concat()
    }
    fn get(&self, rel: &str) -> Option<DiscoveredFile> {
        self.files().into_iter().find(|f| f.rel_path == rel)
    }
    fn rels(&self) -> Vec<String> {
        self.files().into_iter().map(|f| f.rel_path).collect()
    }
}

/// Passes batches on, then cancels after `n` of them (simulates pause or a
/// crash between batches).
struct CancelAfter<S> {
    inner: S,
    left: AtomicUsize,
    token: CancelToken,
}

impl<S: DiscoverySink> DiscoverySink for CancelAfter<S> {
    fn accept_batch(&self, batch: Vec<DiscoveredFile>) -> TrantorResult<()> {
        self.inner.accept_batch(batch)?;
        if self.left.fetch_sub(1, Ordering::SeqCst) <= 1 {
            self.token.cancel();
        }
        Ok(())
    }
}

fn write(root: &Path, rel: &str, bytes: usize) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    fs::write(p, vec![b'x'; bytes]).expect("write");
}

fn scan_root_of(path: &Path, policy: RootPolicy) -> ScanRoot {
    let mut new = NewRoot::new(path);
    new.policy = policy;
    ScanRoot::from_new(RootId::new(1), new)
}

fn walk(root: &ScanRoot, options: ScanOptions) -> Collect {
    let sink = Collect::default();
    let summary = Scanner::new(options)
        .walk(root, &sink, &CancelToken::new())
        .expect("walk");
    assert!(summary.completed);
    sink
}

fn tree() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let r = dir.path();
    write(r, "Docs/report.pdf", 10);
    write(r, "Docs/notes.TXT", 10);
    write(r, "Docs/Sub/photo.jpg", 10);
    write(r, "Tools/setup.exe", 10);
    write(r, "Tools/lib.dll", 10);
    write(r, "Code/main.rs", 10);
    write(r, "Code/node_modules/pkg/index.js", 10);
    write(r, "Code/target/debug/app", 10);
    write(r, "Keys/.env", 10);
    write(r, "Keys/server.pem", 10);
    write(r, "Keys/vault.kdbx", 10);
    write(r, ".ssh/id_rsa", 10);
    write(r, "Private/diary.docx", 10);
    write(r, "scratch.tmp", 10);
    write(r, "~$draft.docx", 10);
    write(r, "Unicode/Ünïcödé 日本語 🙂.md", 10);
    write(r, ".config/app.toml", 10);
    dir
}

#[test]
fn records_every_eligible_file_with_content_rules() {
    let dir = tree();
    let mut policy = RootPolicy::default();
    policy.exclude_globs.push("**/Private/**".into());
    policy.max_content_bytes = 10;
    write(dir.path(), "Docs/big.docx", 11);
    let root = scan_root_of(dir.path(), policy);
    let sink = walk(&root, ScanOptions::default());

    let mut rels = sink.rels();
    rels.sort();
    assert_eq!(
        rels,
        [
            ".config/app.toml",
            "Code/main.rs",
            "Docs/Sub/photo.jpg",
            "Docs/big.docx",
            "Docs/notes.TXT",
            "Docs/report.pdf",
            "Keys/.env",
            "Keys/server.pem",
            "Tools/lib.dll",
            "Tools/setup.exe",
            "Unicode/Ünïcödé 日本語 🙂.md",
        ]
    );

    let report = sink.get("Docs/report.pdf").expect("pdf");
    assert_eq!(report.skip_reason, None);
    assert_eq!(report.state, FileState::Present);
    assert_eq!(report.size_bytes, 10);
    assert_eq!(report.extension.as_deref(), Some("pdf"));
    assert!(report.modified_at.is_some());
    assert_eq!(report.path, dir.path().join("Docs").join("report.pdf"));
    assert!(report.identity.is_some());
    assert_eq!(sink.get("Docs/notes.TXT").expect("txt").skip_reason, None);
    assert_eq!(
        sink.get("Docs/Sub/photo.jpg").expect("jpg").skip_reason,
        None
    );

    for (rel, reason) in [
        ("Tools/setup.exe", reasons::NOT_CONTENT_TYPE),
        ("Tools/lib.dll", reasons::NOT_CONTENT_TYPE),
        ("Code/main.rs", reasons::NOT_CONTENT_TYPE),
        ("Keys/.env", reasons::SENSITIVE_NAME),
        ("Keys/server.pem", reasons::SENSITIVE_NAME),
        ("Docs/big.docx", reasons::TOO_LARGE),
    ] {
        assert_eq!(
            sink.get(rel).expect(rel).skip_reason.as_deref(),
            Some(reason),
            "{rel}"
        );
    }
}

#[test]
fn custom_content_extensions_override_the_profile() {
    let dir = tree();
    let policy = RootPolicy {
        content_extensions: vec!["rs".into()],
        ..RootPolicy::default()
    };
    let sink = walk(&scan_root_of(dir.path(), policy), ScanOptions::default());
    assert_eq!(sink.get("Code/main.rs").expect("rs").skip_reason, None);
    assert_eq!(
        sink.get("Docs/report.pdf")
            .expect("pdf")
            .skip_reason
            .as_deref(),
        Some(reasons::NOT_CONTENT_TYPE)
    );
}

#[test]
fn soft_excludes_can_be_turned_off_but_hard_deny_cannot() {
    let dir = tree();
    let policy = RootPolicy {
        exclude_globs: Vec::new(),
        ..RootPolicy::default()
    };
    let options = ScanOptions {
        soft_excludes: false,
        ..ScanOptions::default()
    };
    let rels = walk(&scan_root_of(dir.path(), policy), options).rels();
    for rel in [
        "scratch.tmp",
        "~$draft.docx",
        "Code/node_modules/pkg/index.js",
        "Private/diary.docx",
    ] {
        assert!(rels.iter().any(|r| r == rel), "{rel} should be recorded");
    }
    for rel in [".ssh/id_rsa", "Keys/vault.kdbx"] {
        assert!(!rels.iter().any(|r| r == rel), "{rel} must stay denied");
    }
}

#[test]
fn trantor_data_dir_is_never_scanned() {
    let dir = tree();
    write(dir.path(), "AppData/Trantor/index.sqlite3", 10);
    let options = ScanOptions {
        denied_paths: vec![dir.path().join("AppData").join("Trantor")],
        ..ScanOptions::default()
    };
    let rels = walk(&scan_root_of(dir.path(), RootPolicy::default()), options).rels();
    assert!(!rels.iter().any(|r| r.starts_with("AppData/Trantor")));
}

#[test]
fn root_inside_a_denied_location_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ssh = dir.path().join(".ssh");
    fs::create_dir(&ssh).expect("mkdir");
    let err = Scanner::default()
        .walk(
            &scan_root_of(&ssh, RootPolicy::default()),
            &Collect::default(),
            &CancelToken::new(),
        )
        .expect_err("denied");
    assert_eq!(err.kind, ErrorKind::Excluded);
}

#[cfg(unix)]
#[test]
fn hidden_files_can_be_skipped() {
    let dir = tree();
    let policy = RootPolicy {
        hidden: HiddenFilePolicy::Skip,
        ..RootPolicy::default()
    };
    let rels = walk(&scan_root_of(dir.path(), policy), ScanOptions::default()).rels();
    assert!(
        !rels
            .iter()
            .any(|r| r.starts_with(".config") || r.ends_with(".env"))
    );
    assert!(rels.iter().any(|r| r == "Docs/report.pdf"));
}

#[test]
fn walk_is_deterministic_and_batched() {
    let dir = tree();
    let root = scan_root_of(dir.path(), RootPolicy::default());
    let options = ScanOptions {
        batch_size: 3,
        ..ScanOptions::default()
    };
    let a = walk(&root, options.clone());
    let b = walk(&root, options);
    assert_eq!(a.rels(), b.rels());
    let batches = a.batches.lock().expect("lock");
    assert!(batches.len() >= 3);
    assert!(batches.iter().all(|b| !b.is_empty() && b.len() <= 3));
    // Walk order: every entry follows the previous one.
    let rels: Vec<_> = batches.concat().into_iter().map(|f| f.rel_path).collect();
    for pair in rels.windows(2) {
        assert_eq!(
            trantor_fs::walk_order(&pair[0], &pair[1]),
            std::cmp::Ordering::Less,
            "{pair:?}"
        );
    }
}

#[test]
fn cancelled_walk_is_not_complete() {
    let dir = tree();
    let cancel = CancelToken::new();
    cancel.cancel();
    let summary = Scanner::default()
        .walk(
            &scan_root_of(dir.path(), RootPolicy::default()),
            &Collect::default(),
            &cancel,
        )
        .expect("walk");
    assert!(!summary.completed);
}

#[test]
fn missing_root_is_offline_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = scan_root_of(&dir.path().join("unplugged"), RootPolicy::default());
    let err = Scanner::default()
        .walk(&root, &Collect::default(), &CancelToken::new())
        .expect_err("offline");
    assert_eq!(err.kind, ErrorKind::Offline);
}

#[test]
fn network_root_requires_opt_in() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut root = scan_root_of(dir.path(), RootPolicy::default());
    root.kind = RootKind::Network;
    let err = Scanner::default()
        .walk(&root, &Collect::default(), &CancelToken::new())
        .expect_err("refused");
    assert_eq!(err.kind, ErrorKind::Config);
    root.policy.allow_network = true;
    Scanner::default()
        .walk(&root, &Collect::default(), &CancelToken::new())
        .expect("allowed");
}

#[cfg(unix)]
#[test]
fn links_are_recorded_not_followed_and_loops_terminate() {
    use std::os::unix::fs::symlink;
    let outside = tempfile::tempdir().expect("outside");
    write(outside.path(), "secret.pdf", 10);
    let dir = tempfile::tempdir().expect("tempdir");
    let r = dir.path();
    write(r, "A/inner.pdf", 10);
    symlink(outside.path(), r.join("to-outside")).expect("link");
    symlink(r.join("A"), r.join("A/loop")).expect("loop");
    symlink(r.join("A"), r.join("alias")).expect("alias");

    // Default: record links, never follow.
    let sink = walk(
        &scan_root_of(r, RootPolicy::default()),
        ScanOptions::default(),
    );
    let rels = sink.rels();
    assert!(!rels.iter().any(|p| p.ends_with("secret.pdf")));
    for link in ["to-outside", "A/loop", "alias"] {
        let f = sink.get(link).expect(link);
        assert_eq!(f.skip_reason.as_deref(), Some(reasons::LINK), "{link}");
        assert_eq!(f.identity, None);
    }

    // Follow within root: the alias is walked once, the loop and the
    // outside link are not.
    let policy = RootPolicy {
        symlinks: SymlinkPolicy::FollowWithinRoot,
        ..RootPolicy::default()
    };
    let sink = walk(&scan_root_of(r, policy), ScanOptions::default());
    let rels = sink.rels();
    assert!(!rels.iter().any(|p| p.ends_with("secret.pdf")));
    assert_eq!(
        sink.get("to-outside")
            .expect("outside")
            .skip_reason
            .as_deref(),
        Some(reasons::LINK_OUTSIDE_ROOT)
    );
    assert_eq!(
        sink.get("A/loop").expect("loop").skip_reason.as_deref(),
        Some(reasons::LINK_LOOP)
    );
    assert!(rels.iter().any(|p| p == "A/inner.pdf"));
    // `alias` points at A, which was already visited through its real path.
    assert_eq!(
        sink.get("alias").expect("alias").skip_reason.as_deref(),
        Some(reasons::LINK_LOOP)
    );

    // Skip: links are not recorded at all.
    let policy = RootPolicy {
        symlinks: SymlinkPolicy::Skip,
        ..RootPolicy::default()
    };
    let rels = walk(&scan_root_of(r, policy), ScanOptions::default()).rels();
    assert!(!rels.iter().any(|p| p == "alias" || p == "to-outside"));
}

#[cfg(unix)]
#[test]
fn unreadable_directory_is_recorded_and_walk_continues() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tree();
    let locked = dir.path().join("Locked");
    write(dir.path(), "Locked/hidden.pdf", 10);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).expect("chmod");
    if fs::read_dir(&locked).is_ok() {
        // Running as root: permissions are not enforced; nothing to test.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod");
        return;
    }
    let sink = walk(
        &scan_root_of(dir.path(), RootPolicy::default()),
        ScanOptions::default(),
    );
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).expect("chmod");
    let f = sink.get("Locked").expect("recorded");
    assert_eq!(f.state, FileState::Unreadable);
    assert_eq!(f.skip_reason.as_deref(), Some(reasons::ACCESS_DENIED));
    assert!(sink.get("Docs/report.pdf").is_some());
}

// ---- End to end with the real store -------------------------------------

fn store_with_root(path: &Path) -> (Store, RootId) {
    let store = Store::open_in_memory().expect("store");
    let root = store.add_root(NewRoot::new(path)).expect("add root");
    (store, root.id)
}

fn present_count(store: &Store, id: RootId) -> u64 {
    store.coverage(Some(id)).expect("coverage").present
}

#[test]
fn scan_root_completes_and_marks_deleted_files_missing() {
    let dir = tree();
    let (store, id) = store_with_root(dir.path());
    let scanner = Scanner::default();

    let first = scanner
        .scan_root(&store, |s| store.scan_sink(s), id, &CancelToken::new())
        .expect("scan");
    assert_eq!(first.outcome, ScanOutcome::Completed);
    assert_eq!(first.generation, Some(1));
    assert_eq!(first.marked_missing, 0);
    let present = present_count(&store, id);
    assert_eq!(present, first.summary.discovered);
    assert_eq!(store.root(id).expect("root").state, RootState::Idle);
    let pdf = store
        .file_by_path(&dir.path().join("Docs").join("report.pdf"))
        .expect("query")
        .expect("indexed");
    assert_eq!(pdf.state, FileState::Present);

    fs::remove_file(dir.path().join("Docs/report.pdf")).expect("rm");
    let second = scanner
        .scan_root(&store, |s| store.scan_sink(s), id, &CancelToken::new())
        .expect("rescan");
    assert_eq!(second.outcome, ScanOutcome::Completed);
    assert_eq!(second.generation, Some(2));
    assert_eq!(second.marked_missing, 1);
    assert_eq!(present_count(&store, id), present - 1);
}

#[test]
fn interrupted_scan_resumes_from_checkpoint_without_rework() {
    let dir = tree();
    for i in 0..20 {
        write(dir.path(), &format!("Bulk/file{i:02}.txt"), 1);
    }
    let (store, id) = store_with_root(dir.path());
    let scanner = Scanner::new(ScanOptions {
        batch_size: 4,
        ..ScanOptions::default()
    });

    let cancel = CancelToken::new();
    let first = scanner
        .scan_root(
            &store,
            |s| CancelAfter {
                inner: store.scan_sink(s),
                left: AtomicUsize::new(2),
                token: cancel.clone(),
            },
            id,
            &cancel,
        )
        .expect("first run");
    assert_eq!(first.outcome, ScanOutcome::Cancelled);
    assert_eq!(first.summary.discovered, 8);
    assert!(!first.summary.completed);
    assert_eq!(store.root(id).expect("root").state, RootState::Idle);

    // "Restart": a fresh run resumes the same generation after the checkpoint.
    let second = scanner
        .scan_root(&store, |s| store.scan_sink(s), id, &CancelToken::new())
        .expect("resume");
    assert_eq!(second.outcome, ScanOutcome::Completed);
    assert!(second.resumed);
    assert_eq!(second.generation, first.generation);
    assert_eq!(second.marked_missing, 0);

    let full = walk(
        &scan_root_of(dir.path(), RootPolicy::default()),
        ScanOptions::default(),
    );
    let total = full.files().len() as u64;
    assert_eq!(first.summary.discovered + second.summary.discovered, total);
    assert_eq!(present_count(&store, id), total);
}

#[test]
fn unplugged_root_goes_offline_without_marking_missing() {
    let parent = tempfile::tempdir().expect("tempdir");
    let drive: PathBuf = parent.path().join("Drive");
    fs::create_dir(&drive).expect("mkdir");
    write(&drive, "Photos/a.jpg", 10);
    write(&drive, "Photos/b.jpg", 10);
    let (store, id) = store_with_root(&drive);
    let scanner = Scanner::default();
    scanner
        .scan_root(&store, |s| store.scan_sink(s), id, &CancelToken::new())
        .expect("scan");
    assert_eq!(present_count(&store, id), 2);

    let unplugged = parent.path().join("Unplugged");
    fs::rename(&drive, &unplugged).expect("unplug");
    let report = scanner
        .scan_root(&store, |s| store.scan_sink(s), id, &CancelToken::new())
        .expect("offline scan");
    assert_eq!(report.outcome, ScanOutcome::Offline);
    assert_eq!(report.marked_missing, 0);
    assert_eq!(store.root(id).expect("root").state, RootState::Offline);
    let coverage = store.coverage(Some(id)).expect("coverage");
    assert_eq!((coverage.offline, coverage.missing), (2, 0));

    fs::rename(&unplugged, &drive).expect("replug");
    let back = scanner
        .scan_root(&store, |s| store.scan_sink(s), id, &CancelToken::new())
        .expect("back");
    assert_eq!(back.outcome, ScanOutcome::Completed);
    assert_eq!(back.marked_missing, 0);
    assert_eq!(present_count(&store, id), 2);
}

#[test]
fn paused_root_is_not_scanned() {
    let dir = tree();
    let (store, id) = store_with_root(dir.path());
    store.set_root_state(id, RootState::Paused).expect("pause");
    let err = Scanner::default()
        .scan_root(&store, |s| store.scan_sink(s), id, &CancelToken::new())
        .expect_err("paused");
    assert_eq!(err.kind, ErrorKind::InvalidInput);
}

#[test]
fn rename_is_detected_by_identity() {
    let dir = tree();
    let (store, id) = store_with_root(dir.path());
    let scanner = Scanner::default();
    scanner
        .scan_root(&store, |s| store.scan_sink(s), id, &CancelToken::new())
        .expect("scan");
    let before = store
        .file_by_path(&dir.path().join("Docs").join("report.pdf"))
        .expect("query")
        .expect("indexed");
    fs::rename(
        dir.path().join("Docs/report.pdf"),
        dir.path().join("Docs/Sub/report-final.pdf"),
    )
    .expect("rename");
    let report = scanner
        .scan_root(&store, |s| store.scan_sink(s), id, &CancelToken::new())
        .expect("rescan");
    assert_eq!(report.marked_missing, 0);
    let after = store
        .file_by_path(&dir.path().join("Docs").join("Sub").join("report-final.pdf"))
        .expect("query")
        .expect("indexed");
    assert_eq!(after.id, before.id);
    assert_eq!(store.path_history(after.id).expect("history").len(), 2);
}
