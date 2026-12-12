//! In-memory [`AppCommands`] implementation over synthetic data.
//!
//! Used by the desktop shell and CLI in Phase 0, and by UI tests afterwards.
//! It implements filename/path matching only and always reports
//! `mode_used = Filename` and `index_incomplete = true`, so nothing downstream
//! mistakes it for real content or semantic search.

use crate::browse::{BrowseOrder, BrowsePage, BrowseRequest, CategoryCounts, FileCategory};
use crate::{AppCommands, DuplicateCounts, DuplicatePage, IndexHealth};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use time::macros::datetime;
use trantor_domain::{
    ErrorKind, ExtractorStatus, FileId, FileRecord, FileState, HashState, IndexStage, MatchKind,
    NewRoot, RootId, RootState, ScanRoot, SearchHit, SearchMode, SearchPage, SearchRequest,
    TrantorError, TrantorResult,
};

/// Mock application backed by a fixed synthetic file list.
#[derive(Debug)]
pub struct MockApp {
    roots: Vec<ScanRoot>,
    files: Vec<FileRecord>,
    paused: AtomicBool,
}

impl Default for MockApp {
    fn default() -> Self {
        Self::with_sample_data()
    }
}

impl MockApp {
    /// A mock with one synthetic root and a handful of synthetic files.
    #[must_use]
    pub fn with_sample_data() -> Self {
        let mut root = ScanRoot::from_new(RootId::new(1), NewRoot::new("C:/TrantorDemo"));
        root.state = RootState::Idle;
        root.scan_generation = 1;
        let samples: &[(&str, u64, FileState)] = &[
            ("finance/budget_final2.xlsx", 18_432, FileState::Present),
            ("finance/budget_final.xlsx", 17_920, FileState::Present),
            (
                "engineering/scada_pressure_telemetry.pdf",
                402_113,
                FileState::Present,
            ),
            (
                "engineering/pump_station_7_commissioning.docx",
                88_004,
                FileState::Present,
            ),
            ("it/database_licensing_review.md", 3_210, FileState::Present),
            ("archive/old_budget_2019.xlsx", 15_001, FileState::Missing),
            ("photos/site_visit_001.jpg", 2_301_442, FileState::Present),
        ];
        let files = samples
            .iter()
            .zip(1..)
            .map(|((rel, size, state), id)| sample_file(&root, FileId::new(id), rel, *size, *state))
            .collect();
        Self {
            roots: vec![root],
            files,
            paused: AtomicBool::new(false),
        }
    }
}

fn sample_file(root: &ScanRoot, id: FileId, rel: &str, size: u64, state: FileState) -> FileRecord {
    FileRecord {
        id,
        root_id: root.id,
        path: root.path.join(rel),
        display_path: rel.to_owned(),
        identity: None,
        size_bytes: size,
        modified_at: Some(datetime!(2026-03-14 09:26:53 UTC)),
        created_at: None,
        extension: rel.rsplit_once('.').map(|(_, e)| e.to_lowercase()),
        mime: None,
        state,
        stage: IndexStage::Metadata,
        extractor: ExtractorStatus::Pending,
        content_hash: HashState::NotHashed,
        last_seen_generation: root.scan_generation,
        detected_type: None,
    }
}

fn score(file: &FileRecord, needle: &str) -> Option<(MatchKind, f32)> {
    let name = file.file_name().to_lowercase();
    let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
    if name == needle || stem == needle {
        Some((MatchKind::ExactFilename, 1.0))
    } else if name.contains(needle) {
        Some((MatchKind::Filename, 0.7))
    } else if file.display_path.to_lowercase().contains(needle) {
        Some((MatchKind::Path, 0.4))
    } else {
        None
    }
}

impl MockApp {
    fn visible(&self, root: Option<RootId>) -> impl Iterator<Item = &FileRecord> {
        self.files
            .iter()
            .filter(move |f| root.is_none_or(|r| r == f.root_id) && f.state == FileState::Present)
    }
}

impl AppCommands for MockApp {
    fn search(&self, request: &SearchRequest) -> TrantorResult<SearchPage> {
        request.validate()?;
        let needle = request.query.trim().to_lowercase();
        let f = &request.filters;
        let mut hits: Vec<SearchHit> = self
            .files
            .iter()
            .filter(|file| f.roots.is_empty() || f.roots.contains(&file.root_id))
            .filter(|file| {
                f.extensions.is_empty()
                    || file
                        .extension
                        .as_ref()
                        .is_some_and(|e| f.extensions.contains(e))
            })
            .filter(|file| f.include_non_present || file.state == FileState::Present)
            .filter_map(|file| {
                let (match_kind, score) = score(file, &needle)?;
                Some(SearchHit {
                    detected_type: None,
                    file_id: file.id,
                    root_id: file.root_id,
                    path: file.path.clone(),
                    display_path: file.display_path.clone(),
                    file_name: file.file_name().to_owned(),
                    modified_at: file.modified_at,
                    size_bytes: file.size_bytes,
                    state: file.state,
                    match_kind,
                    score,
                    chunk_id: None,
                    excerpt: None,
                    provenance: None,
                })
            })
            .collect();
        // Deterministic order: score desc, then path.
        hits.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.display_path.cmp(&b.display_path))
        });
        let total = hits.len() as u64;
        let hits = hits
            .into_iter()
            .skip(request.offset as usize)
            .take(request.limit as usize)
            .collect();
        Ok(SearchPage {
            hits,
            total: Some(total),
            mode_used: SearchMode::Filename,
            index_incomplete: true,
        })
    }

    fn roots(&self) -> TrantorResult<Vec<ScanRoot>> {
        Ok(self.roots.clone())
    }

    fn add_root(&self, _path: &Path) -> TrantorResult<ScanRoot> {
        Err(TrantorError::unsupported(
            "the demo data set cannot add folders",
        ))
    }

    fn remove_root(&self, _id: RootId) -> TrantorResult<()> {
        Err(TrantorError::unsupported(
            "the demo data set cannot remove folders",
        ))
    }

    fn category_counts(&self, root: Option<RootId>) -> TrantorResult<CategoryCounts> {
        let mut c = CategoryCounts::default();
        for f in self.visible(root) {
            c.add(FileCategory::of_extension(f.extension.as_deref()), 1);
        }
        Ok(c)
    }

    fn list_files(&self, request: &BrowseRequest) -> TrantorResult<BrowsePage> {
        let mut files: Vec<FileRecord> = self
            .visible(request.root)
            .filter(|f| {
                request
                    .category
                    .is_none_or(|c| FileCategory::of_extension(f.extension.as_deref()) == c)
            })
            .cloned()
            .collect();
        match request.order {
            BrowseOrder::Recent => {
                files.sort_by(|a, b| b.modified_at.cmp(&a.modified_at).then(a.id.0.cmp(&b.id.0)))
            }
            BrowseOrder::Name => files.sort_by(|a, b| {
                a.file_name()
                    .to_lowercase()
                    .cmp(&b.file_name().to_lowercase())
            }),
            BrowseOrder::Largest => files.sort_by_key(|f| std::cmp::Reverse(f.size_bytes)),
        }
        let total = files.len() as u64;
        let files = files
            .into_iter()
            .skip(request.offset as usize)
            .take(request.limit as usize)
            .collect();
        Ok(BrowsePage { files, total })
    }

    /// The mock has no file contents, so it never reports duplicates.
    fn duplicate_counts(&self, _root: Option<RootId>) -> TrantorResult<DuplicateCounts> {
        Ok(DuplicateCounts::default())
    }

    fn list_duplicates(&self, _request: &BrowseRequest) -> TrantorResult<DuplicatePage> {
        Ok(DuplicatePage::default())
    }

    fn index_health(&self) -> TrantorResult<IndexHealth> {
        let count = |s: FileState| self.files.iter().filter(|f| f.state == s).count() as u64;
        Ok(IndexHealth {
            roots: self.roots.len() as u32,
            files_known: self.files.len() as u64,
            queued: self.files.len() as u64,
            indexed: 0,
            skipped: 0,
            failed: 0,
            stale: count(FileState::Missing),
            inaccessible: count(FileState::Unreadable),
            ..IndexHealth::default()
        })
    }

    fn pause_indexing(&self) -> TrantorResult<()> {
        self.paused.store(true, Ordering::Release);
        Ok(())
    }

    fn resume_indexing(&self) -> TrantorResult<()> {
        self.paused.store(false, Ordering::Release);
        Ok(())
    }

    fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    fn request_rescan(&self, root: RootId) -> TrantorResult<()> {
        if self.roots.iter().any(|r| r.id == root) {
            Ok(())
        } else {
            Err(TrantorError::new(
                ErrorKind::NotFound,
                format!("unknown root {root}"),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(app: &MockApp, q: &str) -> SearchPage {
        app.search(&SearchRequest::new(q)).expect("search")
    }

    #[test]
    fn exact_filename_ranks_first() {
        let app = MockApp::with_sample_data();
        let page = search(&app, "budget_final2.xlsx");
        assert_eq!(page.hits[0].file_name, "budget_final2.xlsx");
        assert_eq!(page.hits[0].match_kind, MatchKind::ExactFilename);
    }

    #[test]
    fn search_is_case_insensitive_and_deterministic() {
        let app = MockApp::with_sample_data();
        let a = search(&app, "BUDGET");
        let b = search(&app, "budget");
        let names = |p: &SearchPage| {
            p.hits
                .iter()
                .map(|h| h.display_path.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&a), names(&b));
        assert_eq!(a.hits.len(), 2, "missing file excluded by default");
    }

    #[test]
    fn missing_files_only_with_opt_in() {
        let app = MockApp::with_sample_data();
        let mut req = SearchRequest::new("budget");
        req.filters.include_non_present = true;
        let page = app.search(&req).expect("search");
        assert!(page.hits.iter().any(|h| h.state == FileState::Missing));
    }

    #[test]
    fn mock_never_claims_complete_or_semantic() {
        let app = MockApp::with_sample_data();
        let page = search(&app, "telemetry");
        assert_eq!(page.mode_used, SearchMode::Filename);
        assert!(page.index_incomplete);
        assert!(!app.index_health().expect("health").is_complete());
    }

    #[test]
    fn extension_filter_and_pagination() {
        let app = MockApp::with_sample_data();
        let mut req = SearchRequest::new("/");
        req.filters.extensions = vec!["xlsx".into()];
        req.limit = 1;
        let page = app.search(&req).expect("search");
        assert_eq!(page.hits.len(), 1);
        assert_eq!(page.total, Some(2));
    }

    #[test]
    fn empty_query_is_rejected() {
        let app = MockApp::with_sample_data();
        assert!(app.search(&SearchRequest::new("")).is_err());
    }

    #[test]
    fn pause_resume_and_unknown_rescan() {
        let app = MockApp::with_sample_data();
        app.pause_indexing().expect("pause");
        assert!(app.is_paused());
        app.resume_indexing().expect("resume");
        assert!(!app.is_paused());
        let err = app
            .request_rescan(RootId::new(999))
            .expect_err("unknown root");
        assert_eq!(err.kind, ErrorKind::NotFound);
    }
}
