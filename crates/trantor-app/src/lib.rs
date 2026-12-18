//! Application layer: the typed command API used by both `trantor-desktop`
//! and `trantor-cli`, plus capability reporting and data-directory policy.
//!
//! [`LocalApp`] is the real implementation over the on-disk index (Phase 1:
//! roots, scanning, filename search). [`MockApp`] is an in-memory
//! implementation over synthetic data, kept for UI tests.

#[cfg(feature = "llm")]
pub mod ai;
pub mod ai_types;
pub mod browse;
pub mod content;
pub mod dupes;
pub mod facts;
pub mod filetype;
pub mod local;
pub mod mock;
pub mod overview;
#[cfg(all(windows, feature = "windows-documents", feature = "semantic"))]
pub mod paddle;
pub mod paths;
pub mod preview;
mod query;
pub use query::SearchPlan;
pub use trantor_storage::TextOptions;
pub mod scan;
#[cfg(feature = "semantic")]
pub mod semantic;
pub mod suggest;

pub use ai_types::{
    AiAnswer, AiAnswerState, AiConfig, AiSource, AiStatus, AiTest, FileSummary, ai_copy,
};
pub use browse::{
    BrowseOrder, BrowsePage, BrowseRequest, CategoryCounts, FileCategory, code_language,
    language_counts, languages_line,
};
pub use dupes::{
    DuplicateCounts, DuplicateStat, HashLookup, RecycleReport, RecycleStatus, other_hash_kind,
    parse_sha256,
};
pub use local::{LocalApp, LocalOptions};
pub use mock::MockApp;
pub use overview::{MatchCount, SearchOverview, SearchSection, SectionSummary, TopFile};
pub use suggest::{FolderSuggestion, suggested_folders};
pub use trantor_storage::DuplicatePage;

use std::path::Path;
use trantor_domain::ports::CrateStatus;
use trantor_domain::{RootId, ScanRoot, SearchPage, SearchRequest, TrantorResult};

/// Aggregated index coverage shown on the health panel (`SPEC.md` UC-10).
/// Never reports "complete" while unreadable or unknown files remain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexHealth {
    pub roots: u32,
    pub files_known: u64,
    pub queued: u64,
    pub indexed: u64,
    pub skipped: u64,
    pub failed: u64,
    pub stale: u64,
    /// Unreadable files plus files of offline roots.
    pub inaccessible: u64,
    /// Roots that have never finished a scan.
    pub unscanned_roots: u64,
    /// Root being scanned right now, if any.
    pub scanning: Option<RootId>,
    /// Files seen so far by the scan in progress.
    pub scan_discovered: u64,
    /// Last background indexing error, shown on the health panel.
    pub last_error: Option<String>,
    /// Documents (Word, Excel, PDF, text...) waiting for text extraction.
    pub documents_pending: u64,
    /// Documents whose text is searchable.
    pub documents_indexed: u64,
    /// Documents whose text could not be read (password, unsupported
    /// format, damaged, too large); still found by name.
    pub documents_unreadable: u64,
    /// Name of the document being read right now, if any.
    pub reading: Option<String>,
    /// Documents started in the current reading pass, including the one in
    /// [`Self::reading`]. Zero when nothing is being read.
    pub reading_done: u64,
    /// Files waiting to be checked for exact duplicates (same-size files
    /// not hashed yet). Not part of [`Self::is_complete`]: search does not
    /// depend on it.
    pub duplicates_pending: u64,
}

impl IndexHealth {
    /// True only when every root has been scanned and nothing is queued,
    /// running, failed, stale or inaccessible.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.queued == 0
            && self.documents_pending == 0
            && self.failed == 0
            && self.stale == 0
            && self.inaccessible == 0
            && self.unscanned_roots == 0
            && self.scanning.is_none()
    }
}

/// State of semantic (meaning-based) search.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SemanticState {
    /// Not compiled into this build.
    #[default]
    Unavailable,
    /// No model chosen (the default): keyword search only.
    Off,
    /// The built-in model is being downloaded.
    Downloading { done: u64, total: u64 },
    /// A model is chosen and is being loaded.
    Loading,
    /// Search uses the model; documents are embedded in the background.
    Ready,
    /// Download or loading failed; the message says why.
    Failed(String),
}

/// State of the optional file-type model (Magika).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum MagikaState {
    /// Not in this build.
    #[default]
    Unavailable,
    /// Not downloaded; Settings offers a Download button.
    NotInstalled,
    Downloading {
        done: u64,
        total: u64,
    },
    /// On this computer and used for files whose name says nothing.
    Ready,
    Failed(String),
}

/// What Settings shows about telling file types from content.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileTypeStatus {
    pub magika: MagikaState,
    /// Size of the model download, in bytes.
    pub download_bytes: u64,
    /// Files checked, and still to check.
    pub checked: u64,
    pub pending: u64,
    /// Files placed in another group than their extension says, by their
    /// first bytes and by the model.
    pub by_signature: u64,
    pub by_magika: u64,
}

/// What the settings screen shows about semantic search.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SemanticStatus {
    pub state: SemanticState,
    /// Display name of the loaded model.
    pub model_name: Option<String>,
    /// What runs the loaded model: "ONNX Runtime" or "tract".
    pub engine: Option<String>,
    /// Size of the built-in model download, in bytes.
    pub download_bytes: u64,
    /// Chunks of text with a vector.
    pub embedded: u64,
    /// Chunks still waiting for one.
    pub pending: u64,
    /// Name of a file whose text is being indexed for meaning right now.
    pub current_file: Option<String>,
    /// True while semantic search is off and the user has not said "not
    /// now": the UI should show the [`semantic_copy`] offer (first run,
    /// then a gentle banner until dismissed).
    pub offer: bool,
    /// The built-in model is already on this computer (an earlier download
    /// or copied in), so turning search by meaning on downloads nothing.
    pub installed: bool,
}

/// User-facing wording about semantic search, shared by the desktop and
/// the CLI so the explanation is the same everywhere. Plain words, no
/// jargon: what it does, what it costs, and that it stays private.
pub mod semantic_copy {
    pub const TITLE: &str = "Search by meaning, not just exact words";
    pub const PITCH: &str = "Trantor can understand what your documents are about. \
With the free search model installed, a search for \"pump pressure problems\" also \
finds a report that only says \"the reservoir pump lost pressure\", and \"money spent \
over plan\" finds your budget overrun sheet. Without it, Trantor still finds files by \
name and by the exact words inside them.";
    pub const PRIVACY: &str = "The model is downloaded once (about 134 MB) from \
Hugging Face and then runs entirely on this computer. Your files never leave it, \
and nothing about you is sent.";
    pub const WHY_SEPARATE: &str = "It is a separate download so the Trantor app \
stays small and you choose whether you want it.";
    pub const DOWNLOAD_BUTTON: &str = "Download search model (134 MB)";
    pub const TURN_ON_BUTTON: &str = "Turn on search by meaning (model already downloaded)";
    pub const NOT_NOW_BUTTON: &str = "Not now";
    pub const OWN_MODEL: &str = "Advanced: use your own ONNX embedding model folder \
(model.onnx and tokenizer.json).";
    pub const AFTER_DOWNLOAD: &str = "Done. Trantor is now reading your documents for \
meaning in the background; results get better as it goes. You can keep searching \
meanwhile.";
    pub const SETTINGS_HINT: &str = "You can download it later from Settings, \
Semantic search.";
    pub const BACKGROUND_BUTTON: &str = "Keep downloading in the background";
    pub const READY_NOTICE: &str = "Search by meaning is ready. New and changed files \
are added to it automatically.";
}

/// Commands the UI and CLI may issue. Implementations must never block the
/// caller on scanning, parsing or embedding; long work is queued.
pub trait AppCommands: Send + Sync {
    fn search(&self, request: &SearchRequest) -> TrantorResult<SearchPage>;
    fn roots(&self) -> TrantorResult<Vec<ScanRoot>>;
    /// Approve a folder for indexing. Does not start a scan; call
    /// [`AppCommands::request_rescan`] for that (ADR-0007: nothing is indexed
    /// before the user confirms). Overlapping roots are refused.
    fn add_root(&self, path: &Path) -> TrantorResult<ScanRoot>;
    /// Forget a root and all of its index data. Source files are untouched.
    fn remove_root(&self, id: RootId) -> TrantorResult<()>;
    /// Visible file counts per file-type category, for one root or all.
    fn category_counts(&self, root: Option<RootId>) -> TrantorResult<CategoryCounts>;
    /// List files without a text query (dashboard drill-down).
    fn list_files(&self, request: &BrowseRequest) -> TrantorResult<BrowsePage>;
    /// Byte-identical duplicate sets per file-type category, for one root or
    /// all. Grows while files are still being checked (`pending`).
    fn duplicate_counts(&self, root: Option<RootId>) -> TrantorResult<DuplicateCounts>;
    /// Files that have a byte-identical copy within the request's root and
    /// category, copies of each set adjacent, most copies first.
    fn list_duplicates(&self, request: &BrowseRequest) -> TrantorResult<DuplicatePage>;
    fn index_health(&self) -> TrantorResult<IndexHealth>;
    /// How many files match `query` as a file name, as exact words inside
    /// documents, and by meaning, per file type, within `roots` (empty =
    /// all). The default groups one combined [`Self::search`].
    fn search_overview(&self, query: &str, roots: &[RootId]) -> TrantorResult<SearchOverview> {
        let page = self.search(&overview::request_for(query, roots))?;
        let meaning = (self.semantic_status().state != SemanticState::Ready)
            .then(|| "Search by meaning is off".to_owned());
        Ok(overview::from_combined(query, &page, meaning))
    }
    fn planned_overview(&self, plan: &SearchPlan) -> TrantorResult<SearchOverview> {
        self.search_overview(&plan.request.query, &plan.request.filters.roots)
    }
    fn planned_section(
        &self,
        plan: &SearchPlan,
        section: SearchSection,
        category: Option<FileCategory>,
    ) -> TrantorResult<SearchPage> {
        self.search_section(
            &plan.request.query,
            &plan.request.filters.roots,
            section,
            category,
        )
    }
    fn planned_matches(
        &self,
        file: trantor_domain::FileId,
        plan: &SearchPlan,
    ) -> TrantorResult<Option<MatchCount>> {
        self.exact_matches(file, &plan.request.query)
    }
    fn spelling_hint(&self, _plan: &SearchPlan) -> TrantorResult<Option<String>> {
        Ok(None)
    }

    /// How often the words of `query` occur in the text of one file (for
    /// the preview of an exact-words match). `None` when its text is not
    /// in the index.
    fn exact_matches(
        &self,
        _file: trantor_domain::FileId,
        _query: &str,
    ) -> TrantorResult<Option<MatchCount>> {
        Ok(None)
    }
    /// The files of one section of [`Self::search_overview`], of one type
    /// (`None` = every type), best first, at most
    /// [`SearchRequest::MAX_LIMIT`].
    fn search_section(
        &self,
        query: &str,
        roots: &[RootId],
        section: SearchSection,
        category: Option<FileCategory>,
    ) -> TrantorResult<SearchPage> {
        let page = self.search(&overview::request_for(query, roots))?;
        Ok(overview::keep_category(
            overview::section_of(page, section),
            category,
        ))
    }
    /// Code files per language ("TypeScript", 120), most first.
    fn code_languages(&self, _root: Option<RootId>) -> TrantorResult<Vec<(String, u64)>> {
        Ok(Vec::new())
    }

    /// File-type checks and the optional model, for Settings.
    fn file_type_status(&self) -> FileTypeStatus {
        FileTypeStatus::default()
    }

    /// Download the file-type model (only ever on the user's request).
    fn download_file_type_model(&self) -> TrantorResult<()> {
        Err(trantor_domain::TrantorError::unsupported(
            "The file-type model is not available in this build",
        ))
    }

    fn cancel_file_type_download(&self) {}

    /// Delete the downloaded file-type model and download it again (the
    /// user pressed "Download again").
    fn redownload_file_type_model(&self) -> TrantorResult<()> {
        self.download_file_type_model()
    }

    /// Delete the built-in search model and download it again.
    fn redownload_semantic_model(&self) -> TrantorResult<()> {
        self.download_semantic_model()
    }

    /// Folder holding the index, settings and downloaded models, reused by
    /// every new version of Trantor.
    fn data_location(&self) -> Option<std::path::PathBuf> {
        None
    }

    /// Read every folder, document and file type again, keeping today's
    /// index usable meanwhile (nothing is deleted first). Returns how many
    /// folders were queued.
    fn reindex_all(&self) -> TrantorResult<usize> {
        let roots = self.roots()?;
        for r in &roots {
            self.request_rescan(r.id)?;
        }
        Ok(roots.len())
    }

    /// What a file's content showed it to be, when that differs from its
    /// extension ("a Windows program"), and whether the model said so.
    fn detected_type(
        &self,
        _file: trantor_domain::FileId,
    ) -> TrantorResult<Option<(String, bool)>> {
        Ok(None)
    }

    // ---- file hashes and duplicate clean-up ---------------------------

    /// The SHA-256 of one file, if known, or why not.
    fn file_hash(&self, _file: trantor_domain::FileId) -> TrantorResult<HashLookup> {
        Ok(HashLookup::Unavailable(
            "Hashes are not available here".to_owned(),
        ))
    }
    /// Calculate one file's SHA-256 now, in the background (the user asked
    /// or opened its details). [`Self::file_hash`] shows the result.
    fn compute_hash(&self, _file: trantor_domain::FileId) -> TrantorResult<()> {
        Err(trantor_domain::TrantorError::unsupported(
            "Hashes are not available here",
        ))
    }
    /// Whether every file is hashed in the background (for search by hash),
    /// not only files that might have a copy.
    fn hash_every_file(&self) -> bool {
        false
    }
    /// Turn hashing of every file on or off (remembered).
    fn set_hash_every_file(&self, _on: bool) -> TrantorResult<()> {
        Err(trantor_domain::TrantorError::unsupported(
            "Hashes are not available here",
        ))
    }
    /// Send the copies `remove` of the file `keep` to the Recycle Bin, in
    /// the background, after checking again that each is still a
    /// byte-identical copy (see [`dupes::recycle_copies`]). Only on the
    /// user's confirmed request. Progress in [`Self::recycle_status`].
    fn recycle_duplicates(
        &self,
        _keep: trantor_domain::FileId,
        _remove: &[trantor_domain::FileId],
    ) -> TrantorResult<()> {
        Err(trantor_domain::TrantorError::unsupported(
            "Removing copies is not available here",
        ))
    }
    /// Progress or outcome of the last [`Self::recycle_duplicates`].
    fn recycle_status(&self) -> RecycleStatus {
        RecycleStatus::Idle
    }
    /// Forget a finished [`RecycleStatus`] once it has been shown.
    fn clear_recycle_status(&self) {}

    fn pause_indexing(&self) -> TrantorResult<()>;
    fn resume_indexing(&self) -> TrantorResult<()>;
    fn is_paused(&self) -> bool;
    fn request_rescan(&self, root: RootId) -> TrantorResult<()>;

    /// Semantic search state (model, download progress, embedding backlog).
    fn semantic_status(&self) -> SemanticStatus {
        SemanticStatus::default()
    }
    /// Download the built-in English model (BGE small) on a background
    /// thread and use it when it verifies. Only ever called on a user's
    /// explicit request: this is Trantor's only network access.
    fn download_semantic_model(&self) -> TrantorResult<()> {
        Err(trantor_domain::TrantorError::unsupported(
            "semantic search is not in this build",
        ))
    }
    /// Stop a download in progress.
    fn cancel_semantic_download(&self) {}
    fn use_multilingual_model(&self) -> TrantorResult<()> {
        Err(trantor_domain::TrantorError::unsupported(
            "Multilingual search is unavailable in this build",
        ))
    }
    /// Use the user's own ONNX embedding model from a folder (`model.onnx`,
    /// `tokenizer.json`, optional `trantor-model.json`).
    fn use_semantic_model_folder(&self, _folder: &Path) -> TrantorResult<()> {
        Err(trantor_domain::TrantorError::unsupported(
            "semantic search is not in this build",
        ))
    }
    /// The user chose "Not now" on the semantic search offer; stop showing
    /// it (Settings still offers the download).
    fn dismiss_semantic_offer(&self) -> TrantorResult<()> {
        Ok(())
    }
    /// Turn semantic search off (vectors stay on disk until re-enabled).
    fn disable_semantic(&self) -> TrantorResult<()> {
        Err(trantor_domain::TrantorError::unsupported(
            "semantic search is not in this build",
        ))
    }

    // ---- optional AI service (OpenAI-compatible) ----------------------

    /// AI settings, connection test, summary progress and the last answer.
    fn ai_status(&self) -> AiStatus {
        AiStatus::default()
    }
    /// Start a connection test of these settings in the background; the
    /// result shows in [`AiStatus::test`]. Sends no file content.
    fn test_ai(&self, _config: &AiConfig) -> TrantorResult<()> {
        Err(no_ai())
    }
    /// Save settings that passed [`Self::test_ai`] (refused otherwise) and
    /// start summarising. The key goes to the OS credential store.
    fn save_ai(&self, _config: &AiConfig) -> TrantorResult<()> {
        Err(no_ai())
    }
    /// Turn the AI service off and delete its key. With `forget_summaries`
    /// the summaries it wrote are deleted too.
    fn remove_ai(&self, _forget_summaries: bool) -> TrantorResult<()> {
        Err(no_ai())
    }
    /// Pause or resume background summaries (remembered).
    fn set_ai_paused(&self, _paused: bool) -> TrantorResult<()> {
        Err(no_ai())
    }
    /// Try files whose summary failed again.
    fn retry_ai_failures(&self) -> TrantorResult<()> {
        Err(no_ai())
    }
    /// Answer a question from the user's files: retrieve locally, send only
    /// the best excerpts, show the answer with its sources. Runs in the
    /// background; see [`AiStatus::answer`].
    fn ask_ai(&self, _question: &str, _roots: &[RootId]) -> TrantorResult<()> {
        Err(no_ai())
    }
    /// Forget the answer shown.
    fn clear_ai_answer(&self) {}
    /// The AI summary of one file, if one was written.
    fn file_summary(&self, _file: trantor_domain::FileId) -> TrantorResult<Option<FileSummary>> {
        Ok(None)
    }
}

fn no_ai() -> trantor_domain::TrantorError {
    trantor_domain::TrantorError::unsupported("AI features are not in this build")
}

/// Status of every feature crate compiled into this build. Crates disabled by
/// Cargo features are absent from the list.
#[must_use]
pub fn capabilities() -> Vec<CrateStatus> {
    #[cfg_attr(
        not(any(
            feature = "semantic",
            feature = "integrity",
            feature = "vision",
            feature = "llm"
        )),
        allow(unused_mut)
    )]
    let mut caps = vec![
        trantor_storage::STATUS,
        trantor_fs::STATUS,
        trantor_extract::STATUS,
        trantor_search::STATUS,
    ];
    #[cfg(feature = "semantic")]
    caps.push(trantor_embed::STATUS);
    #[cfg(feature = "integrity")]
    caps.push(trantor_integrity::STATUS);
    #[cfg(feature = "vision")]
    caps.push(trantor_vision::STATUS);
    #[cfg(feature = "llm")]
    caps.push(trantor_llm::STATUS);
    caps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_capabilities_always_present() {
        let names: Vec<_> = capabilities().iter().map(|c| c.name).collect();
        for core in [
            "trantor-storage",
            "trantor-fs",
            "trantor-extract",
            "trantor-search",
        ] {
            assert!(names.contains(&core), "{core} missing");
        }
    }

    #[test]
    fn health_with_failures_is_not_complete() {
        let h = IndexHealth {
            failed: 1,
            ..IndexHealth::default()
        };
        assert!(!h.is_complete());
        assert!(IndexHealth::default().is_complete());
    }
}
