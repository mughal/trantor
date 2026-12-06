//! First-run folder suggestions (ADR-0007 §1).
//!
//! Suggests the user's Documents, Desktop, Pictures and Downloads. On Windows
//! these are resolved through the Known Folder API (via the `dirs` crate), so
//! redirected and OneDrive-backed folders resolve to their real location.
//! Suggestions are only ever *offered*: nothing is added or scanned until the
//! user confirms.

use std::path::PathBuf;

/// A folder offered on the first-run "Choose what to index" screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderSuggestion {
    pub label: &'static str,
    pub path: PathBuf,
}

/// Existing, distinct, non-overlapping suggested folders, in display order.
#[must_use]
pub fn suggested_folders() -> Vec<FolderSuggestion> {
    let candidates = [
        ("Documents", dirs::document_dir()),
        ("Desktop", dirs::desktop_dir()),
        ("Pictures", dirs::picture_dir()),
        ("Downloads", dirs::download_dir()),
    ];
    dedupe(
        candidates
            .into_iter()
            .filter_map(|(label, p)| p.map(|path| FolderSuggestion { label, path }))
            .filter(|s| s.path.is_dir())
            .collect(),
    )
}

/// Drop duplicates and any folder inside (or containing) an earlier one, since
/// roots may not overlap. On Linux, unconfigured XDG folders fall back to
/// `$HOME`, which would otherwise swallow everything.
fn dedupe(items: Vec<FolderSuggestion>) -> Vec<FolderSuggestion> {
    let home = dirs::home_dir();
    let mut out: Vec<FolderSuggestion> = Vec::new();
    for s in items {
        if home.as_ref() == Some(&s.path) {
            continue;
        }
        if out
            .iter()
            .any(|o| o.path.starts_with(&s.path) || s.path.starts_with(&o.path))
        {
            continue;
        }
        out.push(s);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(label: &'static str, p: &str) -> FolderSuggestion {
        FolderSuggestion {
            label,
            path: PathBuf::from(p),
        }
    }

    #[test]
    fn overlapping_and_duplicate_suggestions_are_dropped() {
        let out = dedupe(vec![
            s("Documents", "/u/docs"),
            s("Desktop", "/u/docs"),
            s("Pictures", "/u/docs/pics"),
            s("Downloads", "/u/dl"),
        ]);
        let labels: Vec<_> = out.iter().map(|s| s.label).collect();
        assert_eq!(labels, ["Documents", "Downloads"]);
    }

    #[test]
    fn suggestions_exist_on_disk() {
        for s in suggested_folders() {
            assert!(s.path.is_dir(), "{}", s.path.display());
        }
    }
}
