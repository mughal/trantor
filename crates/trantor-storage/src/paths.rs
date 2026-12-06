//! Path representation (ADR-0002 §5).
//!
//! Every stored path has a display form (what users see), a normalised
//! lookup key, and, only when the OS path is not valid Unicode, the raw bytes
//! so it can be reopened exactly.

use std::path::{Path, PathBuf};
use unicode_normalization::UnicodeNormalization;

/// Whether lookup keys are case-folded. NTFS is case-insensitive, so keys are
/// folded on Windows; elsewhere two names differing only in case are distinct
/// files and must not collide.
pub const FOLD_CASE: bool = cfg!(windows);

/// Stored forms of one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredPath {
    pub display: String,
    pub key: String,
    pub raw: Option<Vec<u8>>,
}

impl StoredPath {
    pub fn new(path: &Path) -> Self {
        let display = display_form(path);
        let key = normalize_key(&display, FOLD_CASE);
        let raw = if path.to_str().is_some() {
            None
        } else {
            Some(raw_bytes(path))
        };
        Self { display, key, raw }
    }
}

/// Normalised lookup key for an absolute path: `\\?\` prefix removed, `/`
/// separators, Unicode NFC, case-folded on Windows, no trailing separator.
#[must_use]
pub fn path_key(path: &Path) -> String {
    normalize_key(&display_form(path), FOLD_CASE)
}

/// Normalise a path-like string into a lookup key.
#[must_use]
pub fn normalize_key(s: &str, fold_case: bool) -> String {
    let unified: String = s.replace('\\', "/").nfc().collect();
    let mut key = if fold_case {
        // Simple case folding approximation (ADR-0002 §5).
        unified.chars().flat_map(char::to_lowercase).collect()
    } else {
        unified
    };
    while key.len() > 1 && key.ends_with('/') && !key.ends_with(":/") {
        key.pop();
    }
    key
}

/// True if `inner` equals `outer` or lies beneath it. Both are keys.
#[must_use]
pub fn key_is_within(inner: &str, outer: &str) -> bool {
    if inner == outer {
        return true;
    }
    if outer.ends_with('/') {
        inner.starts_with(outer)
    } else {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| rest.starts_with('/'))
    }
}

/// Last component of a `/`-separated relative path.
pub(crate) fn file_name(rel_path: &str) -> &str {
    rel_path.rsplit('/').next().unwrap_or(rel_path)
}

fn display_form(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        s.into_owned()
    }
}

#[cfg(windows)]
fn raw_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect()
}

#[cfg(not(windows))]
fn raw_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

/// Rebuild the OS path from its stored forms.
pub(crate) fn restore(display: &str, raw: Option<&[u8]>) -> PathBuf {
    match raw {
        Some(bytes) => from_raw(bytes),
        None => PathBuf::from(display),
    }
}

#[cfg(windows)]
fn from_raw(bytes: &[u8]) -> PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let (pairs, _) = bytes.as_chunks::<2>();
    let wide: Vec<u16> = pairs.iter().map(|&p| u16::from_le_bytes(p)).collect();
    PathBuf::from(std::ffi::OsString::from_wide(&wide))
}

#[cfg(not(windows))]
fn from_raw(bytes: &[u8]) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_normalise_separators_case_and_unicode() {
        // "é" as e + combining acute must match the precomposed form.
        let decomposed = "C:\\Users\\Ana\\Cafe\u{301}\\Report.PDF";
        let composed = "c:/users/ana/caf\u{e9}/report.pdf";
        assert_eq!(normalize_key(decomposed, true), composed);
        assert_eq!(
            normalize_key("D:\\Data\\", false),
            "D:/Data",
            "trailing separator dropped, case kept"
        );
        assert_eq!(
            normalize_key("C:\\", true),
            "c:/",
            "drive root keeps its slash"
        );
    }

    #[test]
    fn extended_prefix_is_not_part_of_display_or_key() {
        let p = StoredPath::new(Path::new(r"\\?\C:\long\path.txt"));
        assert_eq!(p.display, r"C:\long\path.txt");
        let unc = StoredPath::new(Path::new(r"\\?\UNC\server\share\a.txt"));
        assert_eq!(unc.display, r"\\server\share\a.txt");
    }

    #[test]
    fn containment_respects_component_boundaries() {
        assert!(key_is_within("c:/data/docs", "c:/data"));
        assert!(key_is_within("c:/data", "c:/data"));
        assert!(!key_is_within("c:/database", "c:/data"));
        assert!(key_is_within("c:/anything", "c:/"));
    }

    #[test]
    fn unicode_paths_need_no_raw_bytes() {
        let p = StoredPath::new(Path::new("/corpus/Unicode_файл_ñ.txt"));
        assert!(p.raw.is_none());
        assert_eq!(
            restore(&p.display, None),
            PathBuf::from("/corpus/Unicode_файл_ñ.txt")
        );
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_path_round_trips_through_raw_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let original = PathBuf::from(std::ffi::OsStr::from_bytes(b"/data/bad\xffname.txt"));
        let p = StoredPath::new(&original);
        assert!(p.raw.is_some());
        assert_eq!(restore(&p.display, p.raw.as_deref()), original);
    }

    #[cfg(windows)]
    #[test]
    fn unpaired_surrogate_round_trips_through_raw_bytes() {
        use std::os::windows::ffi::OsStringExt;
        let wide: Vec<u16> = "C:\\bad".encode_utf16().chain([0xD800]).collect();
        let original = PathBuf::from(std::ffi::OsString::from_wide(&wide));
        let p = StoredPath::new(&original);
        assert!(p.raw.is_some());
        assert_eq!(restore(&p.display, p.raw.as_deref()), original);
    }
}
