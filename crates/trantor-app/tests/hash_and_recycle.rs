//! A file's hash, search by hash, and sending duplicate copies to the
//! Recycle Bin (with a stand-in bin, so the test never touches the real one).

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use trantor_app::dupes::{hash_batch, hash_batch_in, recycle_copies, to_hex};
use trantor_app::{AppCommands, BrowseRequest, HashLookup, LocalApp, LocalOptions, SearchSection};
use trantor_domain::ports::FileRepository;
use trantor_domain::{CancelToken, FileId, FileState};
use trantor_storage::HashScope;

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
    std::fs::write(p, bytes).expect("write");
}

fn sha(bytes: &[u8]) -> String {
    to_hex(&Sha256::digest(bytes))
}

const ONE: &[u8] = b"PHOTO-ONE-bytes";
const UNIQUE: &[u8] = b"nothing else is this long";

struct Fixture {
    _files: tempfile::TempDir,
    _data: tempfile::TempDir,
    dir: PathBuf,
    app: LocalApp,
}

fn fixture() -> Fixture {
    let files = tempfile::tempdir().expect("tempdir");
    let d = files.path().to_path_buf();
    write(&d, "photos/a.jpg", ONE);
    write(&d, "backup/a copy.jpg", ONE);
    write(&d, "old/a.jpg", ONE);
    write(&d, "misc/a.jpg.bak", ONE);
    // Same size as ONE, different bytes.
    write(&d, "photos/c.jpg", b"PHOTO-TWO-bytes");
    write(&d, "notes/unique.txt", UNIQUE);
    let data = tempfile::tempdir().expect("data");
    let app = LocalApp::open_with(
        &data.path().join("trantor.sqlite3"),
        LocalOptions {
            background_indexer: false,
        },
    )
    .expect("open");
    let root = app.add_root(&d).expect("add");
    app.scan_now(root.id, &CancelToken::new(), &|_| {})
        .expect("scan");
    hash_batch(app.store(), &|| false).expect("hash");
    Fixture {
        _files: files,
        _data: data,
        dir: d,
        app,
    }
}

fn id_of(app: &LocalApp, path: &Path) -> FileId {
    app.store()
        .file_by_path(path)
        .expect("lookup")
        .expect("indexed")
        .id
}

#[test]
fn search_by_sha256_finds_every_copy() {
    let f = fixture();
    let o = f.app.search_overview(&sha(ONE), &[]).expect("overview");
    assert_eq!(o.sections.len(), 1);
    let s = o.section(SearchSection::Hash).expect("hash section");
    assert_eq!(s.total(), 4);
    assert!(s.unavailable.is_none());
    // Upper case, labelled, as tools print it.
    let typed = format!("SHA256: {}", sha(ONE).to_uppercase());
    let page = f
        .app
        .search_section(&typed, &[], SearchSection::Hash, None)
        .expect("section");
    let mut names: Vec<_> = page.hits.iter().map(|h| h.file_name.clone()).collect();
    names.sort();
    assert_eq!(names, ["a copy.jpg", "a.jpg", "a.jpg", "a.jpg.bak"]);
    assert!(
        page.hits
            .iter()
            .all(|h| h.match_kind == trantor_domain::MatchKind::Hash)
    );
}

#[test]
fn unhashed_files_are_explained_and_hash_every_file_covers_them() {
    let f = fixture();
    let o = f.app.search_overview(&sha(UNIQUE), &[]).expect("overview");
    let s = o.section(SearchSection::Hash).expect("section");
    assert_eq!(s.total(), 0);
    let note = s.unavailable.as_deref().expect("note");
    assert!(note.contains("Hash every file"), "{note}");
    assert!(o.index_incomplete);

    assert!(!f.app.hash_every_file());
    f.app.set_hash_every_file(true).expect("on");
    assert!(f.app.hash_every_file());
    hash_batch_in(f.app.store(), HashScope::Everything, &|| false).expect("hash all");
    let o = f.app.search_overview(&sha(UNIQUE), &[]).expect("overview");
    assert_eq!(o.section(SearchSection::Hash).expect("s").total(), 1);
}

#[test]
fn other_hash_kinds_are_named_not_searched_as_words() {
    let f = fixture();
    let o = f
        .app
        .search_overview("d41d8cd98f00b204e9800998ecf8427e", &[])
        .expect("overview");
    let s = o.section(SearchSection::Hash).expect("section");
    assert_eq!(s.total(), 0);
    assert!(s.unavailable.as_deref().expect("note").contains("MD5"));
    // Ordinary words still search as before.
    let o = f.app.search_overview("photos", &[]).expect("words");
    assert!(o.section(SearchSection::Names).is_some());
}

#[test]
fn file_hash_is_shown_or_computed_on_request() {
    let f = fixture();
    let copy = id_of(&f.app, &f.dir.join("photos/a.jpg"));
    assert_eq!(
        f.app.file_hash(copy).expect("hash"),
        HashLookup::Known(sha(ONE))
    );
    let unique = id_of(&f.app, &f.dir.join("notes/unique.txt"));
    assert_eq!(f.app.file_hash(unique).expect("hash"), HashLookup::NotYet);
    f.app.compute_hash(unique).expect("start");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match f.app.file_hash(unique).expect("hash") {
            HashLookup::Known(h) => {
                assert_eq!(h, sha(UNIQUE));
                break;
            }
            HashLookup::Computing | HashLookup::NotYet if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            other => panic!("unexpected {other:?}"),
        }
    }
}

/// A stand-in Recycle Bin: moves files into `bin`.
fn fake_bin(bin: &Path) -> impl Fn(&Path) -> Result<(), String> + '_ {
    let n = Mutex::new(0u32);
    move |p: &Path| {
        let mut n = n.lock().map_err(|e| e.to_string())?;
        *n += 1;
        std::fs::rename(p, bin.join(format!("{n}"))).map_err(|e| e.to_string())
    }
}

#[test]
fn recycling_keeps_the_chosen_copy_and_rechecks_every_other() {
    let f = fixture();
    let bin = tempfile::tempdir().expect("bin");
    let keep = id_of(&f.app, &f.dir.join("photos/a.jpg"));
    let backup = id_of(&f.app, &f.dir.join("backup/a copy.jpg"));
    let old = id_of(&f.app, &f.dir.join("old/a.jpg"));
    let bak = id_of(&f.app, &f.dir.join("misc/a.jpg.bak"));
    let different = id_of(&f.app, &f.dir.join("photos/c.jpg"));
    // "old/a.jpg" changes after it was checked (same size, other bytes).
    write(&f.dir, "old/a.jpg", b"PHOTO-ONE-bytez");
    let report = recycle_copies(
        f.app.store(),
        keep,
        &[backup, old, bak, different, keep],
        &fake_bin(bin.path()),
        &|_| {},
        &|| false,
    )
    .expect("recycle");
    assert_eq!(report.recycled, 2);
    assert_eq!(report.freed_bytes, 2 * ONE.len() as u64);
    let reasons: Vec<_> = report.skipped.iter().map(|(_, r)| r.as_str()).collect();
    assert_eq!(
        reasons,
        ["it changed since it was checked", "not an identical copy"]
    );
    assert!(f.dir.join("photos/a.jpg").exists(), "kept copy stays");
    assert!(f.dir.join("old/a.jpg").exists(), "changed copy stays");
    assert!(f.dir.join("photos/c.jpg").exists());
    assert!(!f.dir.join("backup/a copy.jpg").exists());
    assert!(!f.dir.join("misc/a.jpg.bak").exists());
    assert_eq!(std::fs::read_dir(bin.path()).expect("bin").count(), 2);
    let gone = f.app.store().file(backup).expect("row");
    assert_eq!(gone.state, FileState::Missing);
    // The set no longer lists the removed copies.
    let page = f
        .app
        .list_duplicates(&BrowseRequest::default())
        .expect("dupes");
    assert!(page.files.iter().all(|x| x.id != backup && x.id != bak));
}

#[test]
fn nothing_is_removed_when_the_kept_copy_changed() {
    let f = fixture();
    let bin = tempfile::tempdir().expect("bin");
    let keep = id_of(&f.app, &f.dir.join("photos/a.jpg"));
    let backup = id_of(&f.app, &f.dir.join("backup/a copy.jpg"));
    write(&f.dir, "photos/a.jpg", b"PHOTO-ONE-bytez");
    let err = recycle_copies(
        f.app.store(),
        keep,
        &[backup],
        &fake_bin(bin.path()),
        &|_| {},
        &|| false,
    )
    .expect_err("refused");
    assert!(
        err.message.contains("nothing was removed"),
        "{}",
        err.message
    );
    assert!(f.dir.join("backup/a copy.jpg").exists());
    assert_eq!(std::fs::read_dir(bin.path()).expect("bin").count(), 0);
}

#[test]
fn recycle_command_reports_progress_and_outcome() {
    let f = fixture();
    let keep = id_of(&f.app, &f.dir.join("photos/a.jpg"));
    // No copies chosen: refused before anything starts.
    assert!(f.app.recycle_duplicates(keep, &[]).is_err());
    assert_eq!(f.app.recycle_status(), trantor_app::RecycleStatus::Idle);
}
