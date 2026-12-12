//! Telling a file's type from its content, so a renamed program counts as
//! a program and a video named `.ts` is not mistaken for TypeScript.
//!
//! Two levels:
//! - Signatures (always on, no download): the first bytes of every file
//!   are compared with fixed markers ("MZ" + "PE" for Windows programs,
//!   ELF, Mach-O, WebAssembly, `#!` scripts, PDF, common pictures, MPEG
//!   transport streams).
//! - Magika (optional): Google's small file-type model, for files whose
//!   name says nothing useful (no extension, or one Trantor does not
//!   group). Downloaded only when the user presses Download in Settings.
//!
//! A result is stored only when it puts the file in another group than
//! its extension does.

use crate::browse::FileCategory;
use std::io::Read;
use std::path::Path;
use trantor_domain::TrantorResult;
use trantor_storage::{KindCheck, KindSource, Store};

/// Check version without the model; files are checked again once it is
/// installed ([`MAGIKA_CHECK`]).
pub const SIGNATURE_CHECK: i64 = 1;
pub const MAGIKA_CHECK: i64 = 2;

/// Bytes read from the start of a file for signatures.
const HEAD: usize = 4096;
/// Files per batch.
const BATCH: u32 = 200;

/// A type key from the file's first bytes, when that type belongs to
/// another group than `ext` says.
#[must_use]
pub fn sniff(head: &[u8], ext: Option<&str>) -> Option<String> {
    let key = signature_key(head, ext)?;
    let group = FileCategory::of_extension(Some(key));
    (group != FileCategory::of_extension(ext)).then(|| key.to_owned())
}

fn signature_key(h: &[u8], ext: Option<&str>) -> Option<&'static str> {
    let starts = |m: &[u8]| h.starts_with(m);
    if is_pe(h) {
        return Some("exe");
    }
    if starts(b"\x7fELF") {
        return Some("elf");
    }
    if starts(&[0xFE, 0xED, 0xFA, 0xCE])
        || starts(&[0xFE, 0xED, 0xFA, 0xCF])
        || starts(&[0xCE, 0xFA, 0xED, 0xFE])
        || starts(&[0xCF, 0xFA, 0xED, 0xFE])
    {
        return Some("macho");
    }
    if starts(b"\0asm") {
        return Some("wasm");
    }
    if starts(b"dex\n") {
        return Some("dex");
    }
    if starts(b"#!") {
        return shebang(h);
    }
    if starts(b"%PDF-") {
        return Some("pdf");
    }
    if starts(b"\x89PNG\r\n\x1a\n") {
        return Some("png");
    }
    if starts(&[0xFF, 0xD8, 0xFF]) {
        return Some("jpg");
    }
    if starts(b"GIF87a") || starts(b"GIF89a") {
        return Some("gif");
    }
    // MPEG transport stream: a sync byte every 188 (or 192) bytes. Only
    // trusted for files named `.ts`, where it decides video vs TypeScript.
    if ext.is_some_and(|e| e.eq_ignore_ascii_case("ts")) {
        let sync = |start: usize, step: usize| {
            h.len() > start + step * 2 && (0..3).all(|i| h[start + i * step] == 0x47)
        };
        if sync(0, 188) || sync(4, 192) {
            return Some("m2ts");
        }
    }
    None
}

/// "MZ" with a "PE\0\0" header where the DOS header points.
fn is_pe(h: &[u8]) -> bool {
    if !h.starts_with(b"MZ") || h.len() < 0x40 {
        return false;
    }
    let at = u32::from_le_bytes([h[0x3C], h[0x3D], h[0x3E], h[0x3F]]) as usize;
    if at + 4 <= h.len() {
        return &h[at..at + 4] == b"PE\0\0";
    }
    // Header beyond what was read: trust "MZ" only for binary content.
    at < 64 * 1024 && h[2..0x40].contains(&0)
}

/// Language of a `#!` script, as a code type key.
fn shebang(h: &[u8]) -> Option<&'static str> {
    let line = h.split(|b| *b == b'\n').next()?;
    let line = std::str::from_utf8(line).ok()?.trim();
    let mut words = line.trim_start_matches("#!").split_whitespace();
    let mut prog = words.next()?.rsplit('/').next()?;
    if prog == "env" {
        prog = words.find(|w| !w.starts_with('-'))?;
    }
    let prog = prog.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    Some(match prog {
        "python" | "pypy" => "py",
        "node" | "nodejs" | "deno" | "bun" => "js",
        "ts-node" | "tsx" => "ts",
        "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish" => "sh",
        "perl" => "pl",
        "ruby" => "rb",
        "php" => "php",
        "pwsh" | "powershell" => "ps1",
        "lua" => "lua",
        "Rscript" => "r",
        _ => return None,
    })
}

/// Whether Magika should look at a file the signatures did not place:
/// only when its name says nothing useful.
#[must_use]
pub fn worth_asking_model(ext: Option<&str>) -> bool {
    FileCategory::of_extension(ext) == FileCategory::Others
}

fn read_head(path: &Path) -> std::io::Result<Vec<u8>> {
    let mut f = std::fs::File::open(path)?;
    let mut buf = vec![0u8; HEAD];
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    buf.truncate(n);
    Ok(buf)
}

/// The optional model, as the checker needs it.
pub trait TypeModel {
    /// A type key for the file, if the model is sure and Trantor groups
    /// that type.
    fn identify(&self, path: &Path) -> Option<&'static str>;
}

/// Check one batch of files. `model` is used when installed. Returns how
/// many files were checked (0 = nothing to do).
pub fn check_batch(
    store: &Store,
    model: Option<&dyn TypeModel>,
    stop: &dyn Fn() -> bool,
) -> TrantorResult<u32> {
    let version = if model.is_some() {
        MAGIKA_CHECK
    } else {
        SIGNATURE_CHECK
    };
    let pending = store.pending_kind_checks(version, BATCH)?;
    if pending.is_empty() {
        return Ok(0);
    }
    let mut results: Vec<(KindCheck, Option<(String, KindSource)>)> = Vec::new();
    for c in pending {
        if stop() {
            break;
        }
        let found = check_one(&c, model);
        results.push((c, found));
    }
    let n = u32::try_from(results.len()).unwrap_or(u32::MAX);
    store.set_kinds(&results, version)?;
    Ok(n)
}

fn check_one(c: &KindCheck, model: Option<&dyn TypeModel>) -> Option<(String, KindSource)> {
    if c.size == 0 {
        return None;
    }
    let ext = c.ext.as_deref();
    // Unreadable files keep their extension; they are not retried until
    // they change.
    let head = read_head(&c.path).ok()?;
    if let Some(k) = sniff(&head, ext) {
        return Some((k, KindSource::Signature));
    }
    if signature_key(&head, ext).is_some() || !worth_asking_model(ext) {
        return None;
    }
    let key = model?.identify(&c.path)?;
    let group = FileCategory::of_extension(Some(key));
    (group != FileCategory::Others && group != FileCategory::of_extension(ext))
        .then(|| (key.to_owned(), KindSource::Magika))
}

/// A readable name for a type key, for the preview ("Windows program").
#[must_use]
pub fn describe(key: &str) -> String {
    match key {
        "exe" => "a Windows program".into(),
        "elf" => "a Linux program".into(),
        "macho" => "a macOS program".into(),
        "wasm" => "a WebAssembly program".into(),
        "dex" => "an Android program".into(),
        "m2ts" => "a video (MPEG transport stream)".into(),
        "pdf" => "a PDF".into(),
        "png" | "jpg" | "gif" => format!("a {} picture", key.to_uppercase()),
        k => match crate::browse::code_language(k) {
            Some(l) => format!("{l} code"),
            None => format!("a .{k} file"),
        },
    }
}

/// Magika, downloaded on request and loaded from disk.
#[cfg(feature = "semantic")]
pub mod model {
    use super::TypeModel;
    use crate::{FileTypeStatus, MagikaState};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use trantor_domain::{CancelToken, ErrorKind, TrantorError, TrantorResult};
    use trantor_embed::magika::{self, Magika};

    impl TypeModel for Magika {
        fn identify(&self, path: &Path) -> Option<&'static str> {
            let features = self.file_features(path).ok()??;
            let found = Magika::identify(self, &[features]).ok()?.pop()??;
            magika::label_key(&found.label)
        }
    }

    /// Download and load state of the model.
    #[derive(Debug)]
    pub struct Engine {
        models_dir: PathBuf,
        loaded: Mutex<Option<Arc<Magika>>>,
        failed: Mutex<Option<String>>,
        downloading: AtomicBool,
        dl_done: AtomicU64,
        dl_total: AtomicU64,
        dl_cancel: Mutex<Option<CancelToken>>,
    }

    impl Engine {
        #[must_use]
        pub fn new(models_dir: PathBuf) -> Self {
            Self {
                models_dir,
                loaded: Mutex::new(None),
                failed: Mutex::new(None),
                downloading: AtomicBool::new(false),
                dl_done: AtomicU64::new(0),
                dl_total: AtomicU64::new(0),
                dl_cancel: Mutex::new(None),
            }
        }

        fn installed(&self) -> bool {
            magika::magika_files().is_installed(&self.models_dir)
        }

        /// The state for Settings.
        #[must_use]
        pub fn state(&self) -> MagikaState {
            if self.downloading.load(Ordering::Acquire) {
                return MagikaState::Downloading {
                    done: self.dl_done.load(Ordering::Relaxed),
                    total: self.dl_total.load(Ordering::Relaxed),
                };
            }
            if let Ok(f) = self.failed.lock()
                && let Some(f) = f.as_ref()
            {
                return MagikaState::Failed(f.clone());
            }
            if self.installed() || magika::magika_files().partial_is_complete(&self.models_dir) {
                MagikaState::Ready
            } else {
                MagikaState::NotInstalled
            }
        }

        /// The model if it is on disk, loading it on first use. Never
        /// downloads.
        pub fn get(&self) -> Option<Arc<Magika>> {
            if self.downloading.load(Ordering::Acquire) {
                return None;
            }
            let mut slot = self.loaded.lock().ok()?;
            if let Some(m) = slot.as_ref() {
                return Some(Arc::clone(m));
            }
            if self.failed.lock().ok()?.is_some() {
                return None;
            }
            let files = magika::magika_files();
            if !files.is_installed(&self.models_dir) {
                if !files.partial_is_complete(&self.models_dir) {
                    return None;
                }
                if let Err(e) = files.finish_from_disk(&self.models_dir) {
                    self.fail(e.message);
                    return None;
                }
            }
            match Magika::load(&files.dir(&self.models_dir)) {
                Ok(m) => {
                    let m = Arc::new(m);
                    *slot = Some(Arc::clone(&m));
                    Some(m)
                }
                Err(e) => {
                    self.fail(e.message);
                    None
                }
            }
        }

        fn fail(&self, message: String) {
            if let Ok(mut f) = self.failed.lock() {
                *f = Some(message);
            }
        }

        /// Download on a new thread (an explicit user action only).
        pub fn start_download(self: &Arc<Self>) -> TrantorResult<()> {
            if self.downloading.swap(true, Ordering::AcqRel) {
                return Ok(());
            }
            if let Ok(mut f) = self.failed.lock() {
                *f = None;
            }
            let files = magika::magika_files();
            self.dl_done.store(0, Ordering::Relaxed);
            self.dl_total.store(files.size(), Ordering::Relaxed);
            let cancel = CancelToken::new();
            if let Ok(mut c) = self.dl_cancel.lock() {
                *c = Some(cancel.clone());
            }
            let me = Arc::clone(self);
            std::thread::Builder::new()
                .name("trantor-filetype-download".into())
                .spawn(move || {
                    let progress = |done: u64, total: u64| {
                        me.dl_done.store(done, Ordering::Relaxed);
                        me.dl_total.store(total, Ordering::Relaxed);
                    };
                    let result = std::fs::create_dir_all(&me.models_dir)
                        .map_err(TrantorError::from)
                        .and_then(|()| files.download(&me.models_dir, &progress, &cancel));
                    if let Err(e) = result
                        && e.kind != ErrorKind::Cancelled
                    {
                        me.fail(format!("download failed: {}", e.message));
                    }
                    me.downloading.store(false, Ordering::Release);
                })
                .map_err(|e| {
                    self.downloading.store(false, Ordering::Release);
                    TrantorError::internal(format!("start download: {e}"))
                })?;
            Ok(())
        }

        /// Delete the installed model and download it again.
        pub fn redownload(self: &Arc<Self>) -> TrantorResult<()> {
            if self.downloading.load(Ordering::Acquire) {
                return Ok(());
            }
            if let Ok(mut slot) = self.loaded.lock() {
                *slot = None;
            }
            let dir = magika::magika_files().dir(&self.models_dir);
            if dir.exists() {
                std::fs::remove_dir_all(&dir)?;
            }
            self.start_download()
        }

        pub fn cancel_download(&self) {
            if let Ok(c) = self.dl_cancel.lock()
                && let Some(c) = c.as_ref()
            {
                c.cancel();
            }
        }

        /// Settings status, with check progress from the index.
        #[must_use]
        pub fn status(&self, store: &trantor_storage::Store) -> FileTypeStatus {
            let magika = self.state();
            let version = if matches!(magika, MagikaState::Ready) {
                super::MAGIKA_CHECK
            } else {
                super::SIGNATURE_CHECK
            };
            let c = store.kind_counts(version).unwrap_or_default();
            FileTypeStatus {
                magika,
                download_bytes: magika::magika_files().size(),
                checked: c.checked,
                pending: c.pending,
                by_signature: c.by_signature,
                by_magika: c.by_magika,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pe() -> Vec<u8> {
        let mut h = vec![0u8; 256];
        h[..2].copy_from_slice(b"MZ");
        h[0x3C] = 0x80;
        h[0x80..0x84].copy_from_slice(b"PE\0\0");
        h
    }

    #[test]
    fn signatures_find_renamed_programs_scripts_and_videos() {
        assert_eq!(sniff(&pe(), Some("txt")).as_deref(), Some("exe"));
        assert_eq!(sniff(&pe(), None).as_deref(), Some("exe"));
        assert_eq!(sniff(&pe(), Some("dll")), None, "already a program");
        assert_eq!(
            sniff(b"MZ is how the memo starts, nothing else", Some("txt")),
            None,
            "text that starts with MZ"
        );
        assert_eq!(sniff(b"\x7fELF\x02\x01\x01", None).as_deref(), Some("elf"));
        assert_eq!(
            sniff(b"#!/usr/bin/env python3\nprint(1)\n", None).as_deref(),
            Some("py")
        );
        assert_eq!(
            sniff(b"#!/bin/bash\necho hi\n", Some("command")).as_deref(),
            Some("sh")
        );
        assert_eq!(sniff(b"#!/usr/bin/env node\n", Some("js")), None);
        assert_eq!(sniff(b"%PDF-1.7\n", Some("dat")).as_deref(), Some("pdf"));
        let mut ts = vec![0u8; 600];
        for i in [0, 188, 376] {
            ts[i] = 0x47;
        }
        assert_eq!(sniff(&ts, Some("ts")).as_deref(), Some("m2ts"));
        assert_eq!(
            sniff(b"export const total = 1;\n", Some("ts")),
            None,
            "TypeScript stays code"
        );
        assert_eq!(sniff(&ts, Some("bin")), None, "only for .ts files");
    }

    #[test]
    fn model_is_asked_only_when_the_name_says_nothing() {
        assert!(worth_asking_model(None));
        assert!(worth_asking_model(Some("dat")));
        assert!(!worth_asking_model(Some("docx")));
        assert!(!worth_asking_model(Some("txt")));
        assert_eq!(describe("exe"), "a Windows program");
        assert_eq!(describe("ts"), "TypeScript code");
    }

    struct Fake;
    impl TypeModel for Fake {
        fn identify(&self, path: &Path) -> Option<&'static str> {
            path.file_name()?
                .to_str()?
                .starts_with("script")
                .then_some("java")
        }
    }

    #[test]
    fn checker_stores_only_changes_of_group() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open_in_memory().expect("store");
        let root = trantor_storage::RootRepository::add_root(
            &store,
            trantor_domain::NewRoot::new(dir.path()),
        )
        .expect("root");
        let files: &[(&str, &[u8])] = &[
            ("setup.txt", &pe()),
            (
                "script",
                b"public class A { public static void main(String[] a) {} }\n",
            ),
            ("notes.txt", b"just some notes\n"),
        ];
        for (n, b) in files {
            std::fs::write(dir.path().join(n), b).expect("write");
        }
        crate::scan::scan_root(
            &store,
            crate::scan::default_walker(Vec::new()).as_ref(),
            root.id,
            &trantor_domain::CancelToken::new(),
            &crate::scan::ScanProgress::default(),
            &|| {},
        )
        .expect("scan");
        let never = || false;
        assert_eq!(check_batch(&store, None, &never).expect("check"), 3);
        assert_eq!(check_batch(&store, None, &never).expect("again"), 0);
        let c = store.kind_counts(SIGNATURE_CHECK).expect("counts");
        assert_eq!((c.by_signature, c.by_magika), (1, 0));
        // With the model, every file is looked at again; only "script"
        // (no extension) is asked.
        assert_eq!(check_batch(&store, Some(&Fake), &never).expect("model"), 3);
        let c = store.kind_counts(MAGIKA_CHECK).expect("counts");
        assert_eq!(
            (c.checked, c.pending, c.by_signature, c.by_magika),
            (3, 0, 1, 1)
        );
    }
}
