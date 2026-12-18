//! GUI-independent view model. All behaviour lives here so it can be tested
//! without opening a window; the egui layer only renders and forwards input.

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use trantor_app::{
    AiAnswerState, AiConfig, AiStatus, AiTest, AppCommands, BrowseOrder, BrowseRequest,
    CategoryCounts, DuplicateCounts, FileCategory, FileSummary, FileTypeStatus, HashLookup,
    IndexHealth, MatchCount, RecycleReport, RecycleStatus, SearchOverview, SearchSection,
    SemanticState, SemanticStatus, ai_copy, semantic_copy, suggested_folders,
};
use trantor_domain::{
    FileId, FileRecord, FileState, HashState, MatchKind, Provenance, RootId, ScanRoot, SearchHit,
    Timestamp,
};

/// Tabs of the Settings window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SettingsTab {
    /// Indexing: folders, pause, rescan.
    #[default]
    General,
    Meaning,
    FileTypes,
    Ai,
}

impl SettingsTab {
    pub const ALL: [Self; 4] = [Self::General, Self::Meaning, Self::FileTypes, Self::Ai];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "Indexing",
            Self::Meaning => "Search by meaning",
            Self::FileTypes => "File types",
            Self::Ai => "AI assistant",
        }
    }
}

/// "1,234,567".
#[must_use]
pub fn with_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// The AI part of the status bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiBadge {
    /// "AI: OpenAI · gpt-4o-mini · 1,234 summaries" or "AI: not set up".
    pub text: String,
    pub tooltip: String,
    pub configured: bool,
}

/// "12 of 134 MB" (or "12 MB" while the size is unknown).
#[must_use]
pub fn download_progress(done: u64, total: u64) -> String {
    const MB: u64 = 1024 * 1024;
    if total == 0 {
        format!("{} MB", done / MB)
    } else {
        format!("{} of {} MB", done / MB, total.div_ceil(MB))
    }
}

/// Rows shown per listing page.
pub const PAGE_SIZE: u32 = 200;

/// Rows loaded for a duplicates listing (the storage maximum).
pub const DUP_PAGE_SIZE: u32 = 500;

/// Give each run of equal hashes a set number (1-based) and copy count.
fn number_sets(rows: Vec<(ListItem, Option<String>)>) -> Vec<ListItem> {
    let mut out: Vec<ListItem> = Vec::with_capacity(rows.len());
    let mut last: Option<String> = None;
    let mut set = 0u32;
    let mut start = 0usize;
    for (mut item, hash) in rows {
        if hash.is_none() || hash != last {
            set += 1;
            start = out.len();
            last = hash;
        }
        item.dup_set = Some(set);
        out.push(item);
        let copies = u32::try_from(out.len() - start).unwrap_or(u32::MAX);
        for i in &mut out[start..] {
            i.dup_copies = copies;
        }
    }
    out
}

/// Files up to this size are hashed as soon as their details are shown;
/// larger ones wait for the "Calculate" button.
pub const AUTO_HASH_BYTES: u64 = 256 * 1024 * 1024;

/// "Keep this copy, move the others to the Recycle Bin", waiting for the
/// user to confirm.
#[derive(Debug, Clone, PartialEq)]
pub struct RecyclePlan {
    pub keep: ListItem,
    /// The other copies, each with its "remove" tick (all ticked at first).
    pub remove: Vec<(ListItem, bool)>,
}

impl RecyclePlan {
    /// Copies ticked for removal and the bytes they use.
    #[must_use]
    pub fn chosen(&self) -> (usize, u64) {
        self.remove
            .iter()
            .filter(|(_, on)| *on)
            .fold((0, 0), |(n, b), (i, _)| (n + 1, b + i.size_bytes))
    }
}

/// How long a footer confirmation stays visible.
const NOTICE_FOR: Duration = Duration::from_secs(6);

/// What the main pane shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// First run: choose folders, then "Start indexing".
    Setup,
    /// Colorful file-type tiles plus recent files.
    Dashboard,
    /// All files of one type.
    Category(FileCategory),
    /// The search panel: a conversation of searches typed in the composer
    /// at the bottom, each answered with result cards per section and type.
    Search,
    /// A result tab opened from a card: the files of one section and type,
    /// with a preview pane. Holds the tab's id.
    Results(u32),
    /// Files that have byte-identical copies, grouped by copy set: of one
    /// type, or of every type (`None`).
    Duplicates(Option<FileCategory>),
}

impl View {
    /// Views that show a file list with a preview pane.
    #[must_use]
    pub const fn is_list(self) -> bool {
        matches!(
            self,
            Self::Category(_) | Self::Results(_) | Self::Duplicates(_)
        )
    }
}

/// One row of a file listing, from either a search hit or a browse result.
#[derive(Debug, Clone, PartialEq)]
pub struct ListItem {
    pub file_id: FileId,
    pub root_id: RootId,
    pub name: String,
    /// Folder part of the path relative to its root ("" at the root).
    pub folder: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified_at: Option<Timestamp>,
    pub state: FileState,
    pub category: FileCategory,
    pub extension: Option<String>,
    pub match_kind: Option<MatchKind>,
    /// Short text around a content match.
    pub excerpt: Option<String>,
    /// Where in the document the content match is ("page 3", "sheet Q1").
    pub location: Option<String>,
    /// Copy set this file belongs to in a duplicates listing (1-based).
    pub dup_set: Option<u32>,
    /// Files in that set.
    pub dup_copies: u32,
}

fn describe(p: &Provenance) -> Option<String> {
    if let Some(n) = p.page {
        Some(format!("page {n}"))
    } else if let Some(n) = p.slide {
        Some(format!("slide {n}"))
    } else {
        p.sheet.as_ref().map(|s| format!("sheet {s}"))
    }
}

fn split_rel(rel: &str) -> (String, String) {
    match rel.rsplit_once('/') {
        Some((dir, name)) => (dir.to_owned(), name.to_owned()),
        None => (String::new(), rel.to_owned()),
    }
}

fn ext_of(name: &str) -> Option<String> {
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, e)| e.to_lowercase())
}

impl ListItem {
    fn from_record(f: FileRecord, roots: &[ScanRoot]) -> Self {
        let rel = relative_to_root(&f.path, f.root_id, roots).unwrap_or(f.display_path.clone());
        let (folder, name) = split_rel(&rel);
        Self {
            file_id: f.id,
            root_id: f.root_id,
            category: FileCategory::of_extension(f.type_key()),
            extension: f.extension,
            name,
            folder,
            path: f.path,
            size_bytes: f.size_bytes,
            modified_at: f.modified_at,
            state: f.state,
            match_kind: None,
            excerpt: None,
            location: None,
            dup_set: None,
            dup_copies: 0,
        }
    }

    fn from_hit(h: SearchHit, roots: &[ScanRoot]) -> Self {
        let rel = relative_to_root(&h.path, h.root_id, roots).unwrap_or(h.display_path.clone());
        let (folder, _) = split_rel(&rel);
        let extension = ext_of(&h.file_name);
        Self {
            file_id: h.file_id,
            root_id: h.root_id,
            category: FileCategory::of_extension(
                h.detected_type.as_deref().or(extension.as_deref()),
            ),
            extension,
            name: h.file_name,
            folder,
            path: h.path,
            size_bytes: h.size_bytes,
            modified_at: h.modified_at,
            state: h.state,
            match_kind: Some(h.match_kind),
            location: h.provenance.as_ref().and_then(describe),
            excerpt: h.excerpt,
            dup_set: None,
            dup_copies: 0,
        }
    }
}

fn relative_to_root(path: &std::path::Path, root: RootId, roots: &[ScanRoot]) -> Option<String> {
    let r = roots.iter().find(|r| r.id == root)?;
    let rel = path.strip_prefix(&r.path).ok()?;
    Some(
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// One search in the search panel and what it found.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatTurn {
    pub query: String,
    pub plan: trantor_app::SearchPlan,
    pub suggestion: Option<String>,
    /// Folder searched (`None` = all folders), named for the reply.
    pub root: Option<RootId>,
    pub scope: String,
    /// Counts per section and type, or why the search failed.
    pub result: Result<SearchOverview, String>,
    /// "Ask AI" was pressed for this question.
    pub asked_ai: bool,
}

/// A tab opened from a result card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultTab {
    pub id: u32,
    pub plan: trantor_app::SearchPlan,
    pub query: String,
    pub root: Option<RootId>,
    pub section: SearchSection,
    /// `None` = every type of the section.
    pub category: Option<FileCategory>,
    /// Selected row, kept while another tab is shown.
    pub selected: Option<usize>,
}

impl ResultTab {
    /// "budget · Names · Sheets".
    #[must_use]
    pub fn title(&self) -> String {
        let q: String = self.query.chars().take(24).collect();
        let q = if q.len() < self.query.len() {
            format!("{q}…")
        } else {
            q
        };
        format!(
            "{q} · {} · {}",
            self.section.short(),
            self.category.map_or("All", FileCategory::label)
        )
    }
}

/// A folder offered on the setup screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupChoice {
    pub label: String,
    pub path: PathBuf,
    pub checked: bool,
}

#[derive(Debug)]
pub struct DesktopState<A: AppCommands> {
    app: A,
    pub view: View,
    /// Folder selected in the navigation pane; `None` = all folders.
    pub root_filter: Option<RootId>,
    pub query: String,
    pub options: trantor_app::TextOptions,
    pub interpret_filters: bool,
    pub offset: time::UtcOffset,
    pub items: Vec<ListItem>,
    pub total: u64,
    pub order: BrowseOrder,
    pub selected: Option<usize>,
    /// Most recently modified files for the dashboard.
    pub recent: Vec<ListItem>,
    pub counts: CategoryCounts,
    /// Code files per language, for the Code tile.
    pub languages: Vec<(String, u64)>,
    /// File-type checks and the optional model (Settings).
    pub filetypes: FileTypeStatus,
    /// Duplicate sets per file type for the selected folder(s).
    pub dupes: DuplicateCounts,
    /// Sets in the open duplicates listing, and bytes the extra copies use.
    pub dup_sets: u64,
    pub dup_extra_bytes: u64,
    pub roots: Vec<ScanRoot>,
    pub health: IndexHealth,
    pub index_incomplete: bool,
    pub error: Option<String>,
    /// Short confirmation shown in the footer ("Added Documents").
    notice: Option<(String, Instant)>,
    pub setup: Vec<SetupChoice>,
    /// Text box for typing a folder path.
    pub folder_input: String,
    /// The "Indexed folders" window is open.
    pub folders_open: bool,
    /// Visible file count per root, refreshed while the folders window is open.
    pub root_files: HashMap<RootId, u64>,
    /// Semantic search state, refreshed with the rest.
    pub semantic: SemanticStatus,
    /// The "Search by meaning" offer is on screen.
    pub offer_open: bool,
    /// The offer was shown (or closed) this session; don't pop it up again.
    offer_shown: bool,
    /// A download or model load is under way and its outcome not yet told.
    awaiting_model: bool,
    /// Shown once the model is ready after a download or folder choice.
    pub model_ready_note: bool,
    /// The settings window is open.
    pub settings_open: bool,
    /// Tab shown in Settings.
    pub settings_tab: SettingsTab,
    /// Text box for the user's own model folder.
    pub model_folder_input: String,
    /// AI service settings, summary progress and the last answer.
    pub ai: AiStatus,
    /// AI settings being typed (Settings window).
    pub ai_input: AiConfig,
    /// The values the last connection test was started with; Save is only
    /// offered while the inputs still equal them and the test passed.
    ai_tested: Option<AiConfig>,
    /// The AI form is open for editing although settings are saved.
    pub ai_editing: bool,
    /// AI summary of the selected file (file, summary if any).
    pub summary: Option<(FileId, Option<FileSummary>)>,
    /// What the selected file's content showed it to be, when that differs
    /// from its extension ("a Windows program"), and whether the file-type
    /// model said so.
    pub detected: Option<(FileId, Option<(String, bool)>)>,
    /// Searches made in the search panel this session, oldest first.
    pub chat: Vec<ChatTurn>,
    /// Result tabs opened from cards, in tab-strip order.
    pub tabs: Vec<ResultTab>,
    next_tab: u32,
    /// How often the search's words occur in the selected file of an
    /// exact-words tab (file, count if its text is indexed).
    pub matches: Option<(FileId, Option<MatchCount>)>,
    /// SHA-256 of the selected file, or why it is not shown.
    pub hash: Option<(FileId, HashLookup)>,
    /// Last file whose hash was calculated automatically (once per file).
    hash_requested: Option<FileId>,
    /// Hash every file, not only possible copies (Settings, General).
    pub hash_every_file: bool,
    /// Copies about to be moved to the Recycle Bin, waiting for "Move".
    pub recycle_plan: Option<RecyclePlan>,
    /// Moving copies to the Recycle Bin (progress), refreshed with the rest.
    pub recycle: RecycleStatus,
    /// Outcome of the last move, shown until closed.
    pub recycle_result: Option<Result<RecycleReport, String>>,
}

impl DesktopState<trantor_app::LocalApp> {
    pub fn local_app(&self) -> &trantor_app::LocalApp {
        &self.app
    }
}

impl<A: AppCommands> DesktopState<A> {
    pub fn new(app: A) -> Self {
        Self::with_suggestions(
            app,
            suggested_folders()
                .into_iter()
                .map(|s| SetupChoice {
                    label: s.label.to_owned(),
                    path: s.path,
                    checked: true,
                })
                .collect(),
        )
    }

    /// Like [`Self::new`] with explicit first-run suggestions (tests).
    pub fn with_suggestions(app: A, setup: Vec<SetupChoice>) -> Self {
        let mut s = Self {
            app,
            view: View::Dashboard,
            root_filter: None,
            query: String::new(),
            options: trantor_app::TextOptions::default(),
            interpret_filters: true,
            offset: time::UtcOffset::UTC,
            items: Vec::new(),
            total: 0,
            order: BrowseOrder::Recent,
            selected: None,
            recent: Vec::new(),
            counts: CategoryCounts::default(),
            languages: Vec::new(),
            filetypes: FileTypeStatus::default(),
            dupes: DuplicateCounts::default(),
            dup_sets: 0,
            dup_extra_bytes: 0,
            roots: Vec::new(),
            health: IndexHealth::default(),
            index_incomplete: false,
            error: None,
            notice: None,
            setup,
            folder_input: String::new(),
            folders_open: false,
            root_files: HashMap::new(),
            semantic: SemanticStatus::default(),
            offer_open: false,
            offer_shown: false,
            awaiting_model: false,
            model_ready_note: false,
            settings_open: false,
            settings_tab: SettingsTab::default(),
            model_folder_input: String::new(),
            ai: AiStatus::default(),
            ai_input: AiConfig::default(),
            ai_tested: None,
            ai_editing: false,
            summary: None,
            detected: None,
            chat: Vec::new(),
            tabs: Vec::new(),
            next_tab: 1,
            matches: None,
            hash: None,
            hash_requested: None,
            hash_every_file: false,
            recycle_plan: None,
            recycle: RecycleStatus::Idle,
            recycle_result: None,
        };
        s.refresh();
        if s.roots.is_empty() {
            s.view = View::Setup;
        } else {
            s.maybe_offer();
        }
        s
    }

    /// Pop up the semantic search offer once per session, when the app
    /// says it should be offered and there is something indexed to search.
    fn maybe_offer(&mut self) {
        if self.semantic.offer && !self.offer_shown && !self.roots.is_empty() {
            self.offer_open = true;
            self.offer_shown = true;
        }
    }

    fn load_semantic(&mut self) {
        self.semantic = self.app.semantic_status();
        if self.awaiting_model {
            match &self.semantic.state {
                SemanticState::Ready => {
                    self.awaiting_model = false;
                    self.model_ready_note = true;
                    // Get out of the way: the status bar takes it from here.
                    self.offer_open = false;
                    self.set_notice(semantic_copy::READY_NOTICE);
                }
                SemanticState::Failed(_) | SemanticState::Off | SemanticState::Unavailable => {
                    self.awaiting_model = false;
                }
                // Download finished; loading waits for document reading and
                // can take a while, so the status bar shows it instead.
                SemanticState::Loading => self.offer_open = false,
                SemanticState::Downloading { .. } => {}
            }
        }
    }

    /// "Download search model": start the download in the background. The
    /// offer window stays open to show progress.
    pub fn download_model(&mut self) {
        self.error = None;
        self.model_ready_note = false;
        if self.report(self.app.download_semantic_model()).is_some() {
            self.awaiting_model = true;
        }
        self.load_semantic();
    }

    pub fn multilingual_model(&mut self) {
        self.error = None;
        self.model_ready_note = false;
        if self.report(self.app.use_multilingual_model()).is_some() {
            self.awaiting_model = true;
        }
        self.load_semantic();
    }

    /// Download the file-type model (the user pressed Download).
    pub fn download_type_model(&mut self) {
        self.error = None;
        self.report(self.app.download_file_type_model());
        self.filetypes = self.app.file_type_status();
    }

    /// Delete and download the file-type model again.
    pub fn redownload_type_model(&mut self) {
        self.error = None;
        self.report(self.app.redownload_file_type_model());
        self.filetypes = self.app.file_type_status();
    }

    /// Delete and download the built-in search model again.
    pub fn redownload_model(&mut self) {
        self.error = None;
        self.model_ready_note = false;
        if self.report(self.app.redownload_semantic_model()).is_some() {
            self.awaiting_model = true;
        }
        self.load_semantic();
    }

    /// Read everything again; the current index stays usable meanwhile.
    pub fn reindex_all(&mut self) {
        if let Some(n) = self.report(self.app.reindex_all()) {
            self.set_notice(format!(
                "Reindexing {n} folder{}; search keeps working meanwhile",
                if n == 1 { "" } else { "s" }
            ));
        }
        self.refresh();
    }

    pub fn cancel_type_download(&mut self) {
        self.app.cancel_file_type_download();
        self.filetypes = self.app.file_type_status();
    }

    pub fn cancel_download(&mut self) {
        self.app.cancel_semantic_download();
        self.awaiting_model = false;
        self.load_semantic();
    }

    /// "Not now" on the offer: remember it, close the offer and say where
    /// to find it later.
    pub fn not_now(&mut self) {
        let _ = self.report(self.app.dismiss_semantic_offer());
        self.offer_open = false;
        self.set_notice(semantic_copy::SETTINGS_HINT);
        self.load_semantic();
    }

    /// Close the offer window without deciding (it comes back next launch).
    pub fn close_offer(&mut self) {
        self.offer_open = false;
        self.model_ready_note = false;
    }

    /// Open Settings on one tab.
    pub fn open_settings_at(&mut self, tab: SettingsTab) {
        self.settings_tab = tab;
        self.open_settings();
    }

    pub fn open_settings(&mut self) {
        self.settings_open = true;
        self.load_semantic();
        self.load_ai();
    }

    /// Use the folder typed in (or picked for) the "own model" box.
    pub fn use_model_folder(&mut self) {
        let typed = self.model_folder_input.trim().to_owned();
        if typed.is_empty() {
            self.error = Some("Type or choose the folder that holds model.onnx".into());
            return;
        }
        self.error = None;
        self.model_ready_note = false;
        if self
            .report(
                self.app
                    .use_semantic_model_folder(std::path::Path::new(&typed)),
            )
            .is_some()
        {
            self.awaiting_model = true;
            self.model_folder_input.clear();
        }
        self.load_semantic();
    }

    pub fn disable_semantic(&mut self) {
        if self.report(self.app.disable_semantic()).is_some() {
            self.set_notice("Search by meaning is off; your files are untouched");
        }
        self.model_ready_note = false;
        self.load_semantic();
    }

    // ---- AI service ------------------------------------------------------

    /// Reload AI status (cheap enough to call while a test or answer runs).
    pub fn load_ai(&mut self) {
        self.ai = self.app.ai_status();
    }

    /// A connection test or an answer is in progress (poll faster).
    #[must_use]
    pub fn ai_busy(&self) -> bool {
        self.ai.test == AiTest::Running || matches!(self.ai.answer, AiAnswerState::Working { .. })
    }

    /// Show the URL/model/key form (first setup, or "Change").
    #[must_use]
    pub fn ai_form_open(&self) -> bool {
        !self.ai.configured || self.ai_editing
    }

    /// "Change settings": fill the form with the saved values (the key is
    /// never read back; leave it empty to keep using no key, or retype it).
    pub fn edit_ai(&mut self) {
        self.ai_editing = true;
        self.ai_input = AiConfig {
            base_url: self.ai.base_url.clone(),
            model: self.ai.model.clone(),
            api_key: String::new(),
        };
        self.ai_tested = None;
    }

    pub fn cancel_ai_edit(&mut self) {
        self.ai_editing = false;
        self.ai_tested = None;
    }

    /// "Test connection" with the values typed.
    pub fn test_ai(&mut self) {
        self.error = None;
        let cfg = self.ai_input.clone();
        if self.report(self.app.test_ai(&cfg)).is_some() {
            self.ai_tested = Some(cfg);
        } else {
            self.ai_tested = None;
        }
        self.load_ai();
    }

    /// Save is enabled only after a passed test of exactly these values.
    #[must_use]
    pub fn can_save_ai(&self) -> bool {
        matches!(self.ai.test, AiTest::Passed(_)) && self.ai_tested.as_ref() == Some(&self.ai_input)
    }

    /// The typed values differ from the ones last tested.
    #[must_use]
    pub fn ai_input_changed_since_test(&self) -> bool {
        self.ai_tested.as_ref().is_some_and(|t| *t != self.ai_input)
    }

    pub fn save_ai(&mut self) {
        if !self.can_save_ai() {
            self.error = Some("Test the connection successfully before saving".into());
            return;
        }
        self.error = None;
        let cfg = self.ai_input.clone();
        if self.report(self.app.save_ai(&cfg)).is_some() {
            self.ai_input.api_key.clear();
            self.ai_tested = None;
            self.ai_editing = false;
            self.set_notice("AI service saved; summaries start in the background");
        }
        self.load_ai();
    }

    /// Turn the AI service off; optionally delete the summaries it wrote.
    pub fn remove_ai(&mut self, forget_summaries: bool) {
        if self.report(self.app.remove_ai(forget_summaries)).is_some() {
            self.set_notice(if forget_summaries {
                "AI service removed and its summaries deleted"
            } else {
                "AI service removed; existing summaries are kept"
            });
            self.ai_input = AiConfig::default();
            self.ai_tested = None;
            self.ai_editing = false;
            self.summary = None;
        }
        self.load_ai();
    }

    pub fn toggle_ai_pause(&mut self) {
        let paused = !self.ai.paused;
        self.report(self.app.set_ai_paused(paused));
        self.load_ai();
    }

    pub fn retry_ai(&mut self) {
        if self.report(self.app.retry_ai_failures()).is_some() {
            self.set_notice("Trying failed summaries again");
        }
        self.load_ai();
    }

    /// "Ask AI" with the text in the composer. Also searches, so the
    /// conversation shows the files found next to the answer.
    pub fn ask_ai(&mut self) {
        let q = self.query.trim().to_owned();
        if q.is_empty() {
            self.error = Some("Type a question in the search box, then press Ask AI".into());
            return;
        }
        self.error = None;
        let roots: Vec<RootId> = self.root_filter.into_iter().collect();
        self.report(self.app.ask_ai(&q, &roots));
        self.run_search();
        if let Some(t) = self.chat.last_mut() {
            t.asked_ai = true;
        }
        self.load_ai();
    }

    pub fn clear_ai_answer(&mut self) {
        self.app.clear_ai_answer();
        self.load_ai();
    }

    /// Load the AI summary of the selected file when the selection changed
    /// (or `force`).
    pub fn sync_summary(&mut self, force: bool) {
        let Some((id, size)) = self.selected_item().map(|i| (i.file_id, i.size_bytes)) else {
            self.summary = None;
            self.detected = None;
            self.hash = None;
            return;
        };
        self.sync_hash(id, size, force);
        if !force && self.summary.as_ref().is_some_and(|(f, _)| *f == id) {
            return;
        }
        let s = self.app.file_summary(id).ok().flatten();
        self.summary = Some((id, s));
        let d = self.app.detected_type(id).ok().flatten();
        self.detected = Some((id, d));
    }

    /// Look up the selected file's hash; calculate it at once when it is
    /// missing and the file is small enough.
    fn sync_hash(&mut self, id: FileId, size: u64, force: bool) {
        let have = self.hash.as_ref().is_some_and(|(f, _)| *f == id);
        let computing = matches!(&self.hash, Some((f, HashLookup::Computing)) if *f == id);
        if have && !force && !computing {
            return;
        }
        let Ok(h) = self.app.file_hash(id) else {
            self.hash = None;
            return;
        };
        if h == HashLookup::NotYet && size <= AUTO_HASH_BYTES && self.hash_requested != Some(id) {
            self.hash_requested = Some(id);
            if self.app.compute_hash(id).is_ok() {
                self.hash = Some((id, HashLookup::Computing));
                return;
            }
        }
        self.hash = Some((id, h));
    }

    /// "Calculate" pressed for the selected file's hash.
    pub fn calculate_hash(&mut self) {
        let Some(id) = self.selected_item().map(|i| i.file_id) else {
            return;
        };
        self.hash_requested = Some(id);
        match self.app.compute_hash(id) {
            Ok(()) => self.hash = Some((id, HashLookup::Computing)),
            Err(e) => self.error = Some(e.message),
        }
    }

    /// Turn hashing of every file on or off (Settings).
    pub fn set_hash_every_file(&mut self, on: bool) {
        if self.report(self.app.set_hash_every_file(on)).is_some() {
            self.hash_every_file = on;
            self.set_notice(if on {
                "Every file will be hashed in the background"
            } else {
                "Only files that may have a copy will be hashed"
            });
        }
    }

    /// Start "keep the selected copy" in a duplicates listing: every other
    /// copy of its set is offered for the Recycle Bin, for confirmation.
    pub fn plan_keep_selected(&mut self) {
        let Some(keep) = self.selected_item().cloned() else {
            return;
        };
        let remove: Vec<(ListItem, bool)> = self
            .other_copies()
            .into_iter()
            .map(|i| (i.clone(), true))
            .collect();
        if remove.is_empty() || keep.state != FileState::Present {
            return;
        }
        self.recycle_plan = Some(RecyclePlan { keep, remove });
    }

    /// "Move to Recycle Bin" pressed in the confirmation.
    pub fn confirm_recycle(&mut self) {
        let Some(plan) = self.recycle_plan.take() else {
            return;
        };
        let ids: Vec<FileId> = plan
            .remove
            .iter()
            .filter(|(_, on)| *on)
            .map(|(i, _)| i.file_id)
            .collect();
        if ids.is_empty() {
            return;
        }
        if self
            .report(self.app.recycle_duplicates(plan.keep.file_id, &ids))
            .is_some()
        {
            self.recycle = self.app.recycle_status();
        }
    }

    /// Pick up progress of a move to the Recycle Bin; when it ends, keep its
    /// outcome for display and reload the counts and listing.
    pub fn sync_recycle(&mut self) {
        let was_running = matches!(self.recycle, RecycleStatus::Running { .. });
        self.recycle = self.app.recycle_status();
        let outcome = match &self.recycle {
            RecycleStatus::Done(r) => Some(Ok(r.clone())),
            RecycleStatus::Failed(e) => Some(Err(e.clone())),
            _ => None,
        };
        if let Some(o) = outcome {
            self.app.clear_recycle_status();
            self.recycle = RecycleStatus::Idle;
            self.recycle_result = Some(o);
            if let Some(d) = self.report(self.app.duplicate_counts(self.root_filter)) {
                self.dupes = d;
            }
            self.reload();
        } else if was_running && self.recycle == RecycleStatus::Idle {
            self.reload();
        }
    }

    /// Count the search's words in the selected file when an exact-words
    /// tab is shown and the selection changed.
    pub fn sync_matches(&mut self) {
        let tab = self
            .current_tab()
            .filter(|t| t.section == SearchSection::Content)
            .map(|t| t.plan.clone());
        let (Some(plan), Some(id)) = (tab, self.selected_item().map(|i| i.file_id)) else {
            self.matches = None;
            return;
        };
        if self.matches.as_ref().is_some_and(|(f, _)| *f == id) {
            return;
        }
        let m = self.app.planned_matches(id, &plan).ok().flatten();
        self.matches = Some((id, m));
    }

    /// Footer text about AI summaries, when the service is configured.
    #[must_use]
    /// The AI part of the status bar: which service and model, and how
    /// many summaries exist. `None` when AI is not in this build.
    pub fn ai_badge(&self) -> Option<AiBadge> {
        let a = &self.ai;
        if !a.available {
            return None;
        }
        if !a.configured {
            return Some(AiBadge {
                text: "AI: not set up".into(),
                tooltip: "No AI service is connected, so there are no summaries and no Ask AI. \
                          Click to set one up in Settings."
                    .into(),
                configured: false,
            });
        }
        let provider = ai_copy::provider_name(&a.base_url, &a.host);
        let model = if a.model.trim().is_empty() {
            "default model"
        } else {
            a.model.trim()
        };
        let mut tooltip = format!(
            "{provider}, model {model}\n{} ({} {}).\n{} summar{} written, {} to go",
            a.base_url,
            a.host,
            a.where_label,
            with_thousands(a.done),
            if a.done == 1 { "y" } else { "ies" },
            with_thousands(a.pending),
        );
        if a.failed > 0 {
            tooltip.push_str(&format!(
                ", {} could not be written",
                with_thousands(a.failed)
            ));
        }
        tooltip.push_str(".\nClick to open AI settings.");
        Some(AiBadge {
            text: format!(
                "AI: {provider} \u{b7} {model} \u{b7} {} summar{}",
                with_thousands(a.done),
                if a.done == 1 { "y" } else { "ies" }
            ),
            tooltip,
            configured: true,
        })
    }

    /// What the summary worker is doing, next to [`Self::ai_badge`].
    pub fn ai_status_text(&self) -> Option<String> {
        let a = &self.ai;
        if !a.configured {
            return None;
        }
        let to_go = format!("{} to go", with_thousands(a.pending));
        Some(if a.paused {
            format!("Summaries paused ({to_go})")
        } else if self.app.is_paused() {
            format!("Summaries wait while indexing is paused ({to_go})")
        } else if let Some(p) = &a.problem {
            format!("Summaries waiting: {p}")
        } else if let Some(f) = &a.working_on {
            format!("Summarising {f} ({to_go})")
        } else if a.pending > 0 {
            format!("Summaries: {to_go}")
        } else {
            "Summaries up to date".to_owned()
        })
    }

    /// Show a short confirmation in the footer for a few seconds.
    pub fn set_notice(&mut self, text: impl Into<String>) {
        self.notice = Some((text.into(), Instant::now()));
    }

    pub fn app(&self) -> &A {
        &self.app
    }

    fn report<T>(&mut self, r: trantor_domain::TrantorResult<T>) -> Option<T> {
        match r {
            Ok(v) => Some(v),
            Err(e) => {
                self.error = Some(e.message);
                None
            }
        }
    }

    /// Reload roots, health and counts. Reloads the open listing when the
    /// number of known files changed (indexing in progress), keeping the
    /// selected file selected.
    pub fn refresh(&mut self) {
        let before = self.health.files_known;
        if let Some(r) = self.report(self.app.roots()) {
            self.roots = r;
        }
        if self
            .root_filter
            .is_some_and(|id| !self.roots.iter().any(|r| r.id == id))
        {
            self.root_filter = None;
        }
        if let Some(h) = self.report(self.app.index_health()) {
            self.health = h;
        }
        self.load_semantic();
        self.load_ai();
        self.hash_every_file = self.app.hash_every_file();
        self.sync_recycle();
        self.sync_summary(true);
        if let Some(c) = self.report(self.app.category_counts(self.root_filter)) {
            self.counts = c;
        }
        if let Some(l) = self.report(self.app.code_languages(self.root_filter)) {
            self.languages = l;
        }
        self.filetypes = self.app.file_type_status();
        let dupes_before = self.dupes.all;
        if let Some(d) = self.report(self.app.duplicate_counts(self.root_filter)) {
            self.dupes = d;
        }
        if self.dupes.all != dupes_before && matches!(self.view, View::Duplicates(_)) {
            self.reload();
        }
        if self.folders_open {
            self.load_root_files();
        }
        if self.health.files_known != before || self.recent.is_empty() {
            self.reload();
        }
    }

    fn load_root_files(&mut self) {
        let ids: Vec<RootId> = self.roots.iter().map(|r| r.id).collect();
        let mut counts = HashMap::new();
        for id in ids {
            if let Some(c) = self.report(self.app.category_counts(Some(id))) {
                counts.insert(id, c.total());
            }
        }
        self.root_files = counts;
    }

    /// Open the "Indexed folders" window.
    pub fn open_folders(&mut self) {
        self.folders_open = true;
        self.load_root_files();
    }

    /// Queue a rescan of every folder.
    pub fn rescan_all(&mut self) {
        let ids: Vec<RootId> = self.roots.iter().map(|r| r.id).collect();
        for id in &ids {
            let r = self.app.request_rescan(*id);
            self.report(r);
        }
        if !ids.is_empty() {
            self.set_notice(format!("Rescan queued for {} folder(s)", ids.len()));
        }
        self.refresh();
    }

    /// Re-run whatever the main pane shows.
    pub fn reload(&mut self) {
        let keep = self.selected_item().map(|i| i.file_id);
        match self.view {
            View::Setup => {}
            View::Dashboard => self.load_recent(),
            View::Category(c) => self.load_category(c),
            View::Search => {}
            View::Results(id) => self.load_tab(id),
            View::Duplicates(c) => self.load_duplicates(c),
        }
        self.selected = keep
            .and_then(|id| self.items.iter().position(|i| i.file_id == id))
            .or(self.selected.filter(|i| *i < self.items.len()));
    }

    fn load_recent(&mut self) {
        let req = BrowseRequest {
            root: self.root_filter,
            limit: 12,
            ..BrowseRequest::default()
        };
        if let Some(page) = self.report(self.app.list_files(&req)) {
            self.recent = page
                .files
                .into_iter()
                .map(|f| ListItem::from_record(f, &self.roots))
                .collect();
        }
    }

    fn load_category(&mut self, c: FileCategory) {
        let req = BrowseRequest {
            root: self.root_filter,
            category: Some(c),
            order: self.order,
            offset: 0,
            limit: PAGE_SIZE,
        };
        if let Some(page) = self.report(self.app.list_files(&req)) {
            self.total = page.total;
            self.items = page
                .files
                .into_iter()
                .map(|f| ListItem::from_record(f, &self.roots))
                .collect();
            self.index_incomplete = self.health.scanning.is_some();
        }
    }

    fn load_duplicates(&mut self, c: Option<FileCategory>) {
        let req = BrowseRequest {
            root: self.root_filter,
            category: c,
            order: BrowseOrder::Largest,
            offset: 0,
            limit: DUP_PAGE_SIZE,
        };
        if let Some(page) = self.report(self.app.list_duplicates(&req)) {
            self.total = page.total_files;
            self.dup_sets = page.total_sets;
            self.dup_extra_bytes = page.extra_bytes;
            self.items = number_sets(
                page.files
                    .into_iter()
                    .map(|f| {
                        let hash = match &f.content_hash {
                            HashState::Hashed(h) => Some(h.clone()),
                            _ => None,
                        };
                        (ListItem::from_record(f, &self.roots), hash)
                    })
                    .collect(),
            );
            self.index_incomplete = self.dupes.pending > 0 || self.health.scanning.is_some();
        }
    }

    /// Open the duplicates list for one file type, or for every type.
    pub fn show_duplicates(&mut self, c: Option<FileCategory>) {
        self.save_tab_selection();
        self.view = View::Duplicates(c);
        self.selected = None;
        self.load_duplicates(c);
        self.selected = (!self.items.is_empty()).then_some(0);
    }

    /// The other copies of the selected file (same set), for the preview.
    #[must_use]
    pub fn other_copies(&self) -> Vec<&ListItem> {
        let Some(sel) = self.selected_item() else {
            return Vec::new();
        };
        let Some(set) = sel.dup_set else {
            return Vec::new();
        };
        self.items
            .iter()
            .filter(|i| i.dup_set == Some(set) && i.file_id != sel.file_id)
            .collect()
    }

    fn scope_name(&self, root: Option<RootId>) -> String {
        root.and_then(|id| self.roots.iter().find(|r| r.id == id))
            .map_or_else(|| "all folders".to_owned(), |r| r.display_name.clone())
    }

    /// Send what is typed in the composer: add a search to the conversation
    /// with counts per section and file type, and clear the composer.
    /// Nothing happens for an empty composer.
    pub fn run_search(&mut self) {
        self.error = None;
        let q = self.query.trim().to_owned();
        self.view = View::Search;
        self.items.clear();
        self.selected = None;
        if q.is_empty() {
            return;
        }
        let roots: Vec<RootId> = self.root_filter.into_iter().collect();
        let plan = if self.interpret_filters {
            trantor_app::SearchPlan::parse(
                &q,
                &roots,
                self.options,
                time::OffsetDateTime::now_utc().to_offset(self.offset),
            )
        } else {
            let mut p = trantor_app::SearchPlan::literal(&q, &roots);
            p.options = self.options;
            p
        };
        let result = self.app.planned_overview(&plan).map_err(|e| e.message);
        let suggestion = if result.as_ref().is_ok_and(|o| {
            o.section(SearchSection::Hash).is_none()
                && [SearchSection::Names, SearchSection::Content]
                    .iter()
                    .all(|&s| o.section(s).is_none_or(|c| c.total() == 0))
        }) {
            self.app.spelling_hint(&plan).unwrap_or_else(|e| {
                self.error = Some(e.message);
                None
            })
        } else {
            None
        };
        self.chat.push(ChatTurn {
            query: q,
            plan,
            suggestion,
            root: self.root_filter,
            scope: self.scope_name(self.root_filter),
            result,
            asked_ai: false,
        });
        self.query.clear();
    }

    /// Show the search panel (Ctrl+K, "Search" in the navigation).
    pub fn show_search(&mut self) {
        self.save_tab_selection();
        self.view = View::Search;
        self.items.clear();
        self.selected = None;
    }

    /// Rerun only after a click, preserving the original scope and date range.
    pub fn accept_suggestion(&mut self, index: usize) {
        let Some(mut turn) = self.chat.get(index).cloned() else {
            return;
        };
        let Some(word) = turn.suggestion.take() else {
            return;
        };
        turn.plan.request.query = word.clone();
        turn.query = word;
        turn.asked_ai = false;
        turn.result = self.app.planned_overview(&turn.plan).map_err(|e| e.message);
        self.chat.push(turn);
    }

    /// Forget the conversation (result tabs stay open).
    pub fn clear_chat(&mut self) {
        self.chat.clear();
    }

    /// Open a result card as a tab (or switch to the tab already showing
    /// it): the files of `section` and `category` for search `turn`.
    pub fn open_results(
        &mut self,
        turn: usize,
        section: SearchSection,
        category: Option<FileCategory>,
    ) {
        let Some(t) = self.chat.get(turn) else {
            return;
        };
        let (query, root) = (t.query.clone(), t.root);
        let id = if let Some(tab) = self.tabs.iter().find(|x| {
            x.query == query
                && x.plan == t.plan
                && x.root == root
                && x.section == section
                && x.category == category
        }) {
            tab.id
        } else {
            let id = self.next_tab;
            self.next_tab += 1;
            self.tabs.push(ResultTab {
                id,
                plan: t.plan.clone(),
                query,
                root,
                section,
                category,
                selected: None,
            });
            id
        };
        self.show_tab(id);
    }

    fn save_tab_selection(&mut self) {
        if let View::Results(id) = self.view {
            let sel = self.selected;
            if let Some(t) = self.tabs.iter_mut().find(|t| t.id == id) {
                t.selected = sel;
            }
        }
    }

    /// Switch to an open result tab.
    pub fn show_tab(&mut self, id: u32) {
        if !self.tabs.iter().any(|t| t.id == id) {
            return;
        }
        self.save_tab_selection();
        self.view = View::Results(id);
        self.matches = None;
        self.selected = None;
        self.load_tab(id);
        let keep = self
            .tabs
            .iter()
            .find(|t| t.id == id)
            .and_then(|t| t.selected);
        self.selected = keep
            .filter(|i| *i < self.items.len())
            .or_else(|| (!self.items.is_empty()).then_some(0));
    }

    /// Close a result tab; closing the one shown goes to its neighbour, or
    /// back to the search panel.
    pub fn close_tab(&mut self, id: u32) {
        let Some(pos) = self.tabs.iter().position(|t| t.id == id) else {
            return;
        };
        self.tabs.remove(pos);
        if self.view == View::Results(id) {
            let next = self
                .tabs
                .get(pos)
                .or_else(|| pos.checked_sub(1).and_then(|p| self.tabs.get(p)))
                .map(|t| t.id);
            self.view = View::Search;
            match next {
                Some(n) => self.show_tab(n),
                None => self.show_search(),
            }
        }
    }

    /// The tab on screen, if a result tab is shown.
    #[must_use]
    pub fn current_tab(&self) -> Option<&ResultTab> {
        match self.view {
            View::Results(id) => self.tabs.iter().find(|t| t.id == id),
            _ => None,
        }
    }

    fn load_tab(&mut self, id: u32) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id).cloned() else {
            return;
        };
        match self
            .app
            .planned_section(&tab.plan, tab.section, tab.category)
        {
            Ok(page) => {
                self.total = page.total.unwrap_or(page.hits.len() as u64);
                self.index_incomplete = page.index_incomplete || self.health.scanning.is_some();
                self.items = page
                    .hits
                    .into_iter()
                    .map(|h| ListItem::from_hit(h, &self.roots))
                    .collect();
            }
            Err(e) => {
                self.items.clear();
                self.total = 0;
                self.error = Some(e.message);
            }
        }
    }

    pub fn show_dashboard(&mut self) {
        self.save_tab_selection();
        self.view = if self.roots.is_empty() {
            View::Setup
        } else {
            View::Dashboard
        };
        self.items.clear();
        self.selected = None;
        self.load_recent();
    }

    pub fn show_category(&mut self, c: FileCategory) {
        self.save_tab_selection();
        self.view = View::Category(c);
        self.selected = None;
        self.load_category(c);
        self.selected = (!self.items.is_empty()).then_some(0);
    }

    /// Select a folder in the navigation pane (`None` = all folders).
    pub fn select_root(&mut self, root: Option<RootId>) {
        self.root_filter = root;
        if let Some(c) = self.report(self.app.category_counts(root)) {
            self.counts = c;
        }
        if let Some(l) = self.report(self.app.code_languages(root)) {
            self.languages = l;
        }
        if self.view == View::Setup {
            self.view = View::Dashboard;
        }
        self.selected = None;
        self.reload();
        if self.view == View::Dashboard {
            self.load_recent();
        }
    }

    pub fn set_order(&mut self, order: BrowseOrder) {
        self.order = order;
        self.reload();
    }

    #[must_use]
    pub fn selected_item(&self) -> Option<&ListItem> {
        self.selected.and_then(|i| self.items.get(i))
    }

    pub fn select_next(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected = Some(
            self.selected
                .map_or(0, |i| (i + 1).min(self.items.len() - 1)),
        );
    }

    pub fn select_prev(&mut self) {
        if self.items.is_empty() {
            return;
        }
        self.selected = Some(self.selected.map_or(0, |i| i.saturating_sub(1)));
    }

    /// Esc: in the search panel, clear the composer; in a result tab, go
    /// back to the search panel; elsewhere go home.
    pub fn cancel(&mut self) {
        self.error = None;
        match self.view {
            View::Setup => self.query.clear(),
            View::Search => self.query.clear(),
            View::Results(_) => self.show_search(),
            _ => {
                self.query.clear();
                self.show_dashboard();
            }
        }
    }

    /// Indexing was left paused (now or when Trantor was last closed).
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.app.is_paused()
    }

    pub fn toggle_pause(&mut self) {
        let r = if self.app.is_paused() {
            self.app.resume_indexing()
        } else {
            self.app.pause_indexing()
        };
        self.report(r);
    }

    /// Add one folder and start scanning it.
    pub fn add_folder(&mut self, path: PathBuf) -> bool {
        self.error = None;
        let Some(root) = self.report(self.app.add_root(&path)) else {
            return false;
        };
        self.report(self.app.request_rescan(root.id));
        self.set_notice(format!(
            "Added {} and started indexing it",
            root.display_name
        ));
        self.refresh();
        if self.view == View::Setup {
            self.show_dashboard();
        }
        true
    }

    /// Add the folder typed into [`Self::folder_input`].
    pub fn add_typed_folder(&mut self) {
        let typed = self.folder_input.trim().trim_matches('"').to_owned();
        if typed.is_empty() {
            return;
        }
        if self.view == View::Setup {
            // On the setup screen a typed folder joins the ticked list.
            self.setup.push(SetupChoice {
                label: PathBuf::from(&typed)
                    .file_name()
                    .map_or_else(|| typed.clone(), |n| n.to_string_lossy().into_owned()),
                path: PathBuf::from(&typed),
                checked: true,
            });
            self.folder_input.clear();
        } else if self.add_folder(PathBuf::from(typed)) {
            self.folder_input.clear();
        }
    }

    /// "Start indexing" on the setup screen: add every ticked folder and
    /// queue its scan. Nothing is added or scanned before this (ADR-0007).
    pub fn start_indexing(&mut self) {
        self.error = None;
        let mut problems = Vec::new();
        let mut added = 0;
        for choice in self.setup.iter().filter(|c| c.checked) {
            match self.app.add_root(&choice.path) {
                Ok(root) => {
                    added += 1;
                    if let Err(e) = self.app.request_rescan(root.id) {
                        problems.push(format!("{}: {}", choice.label, e.message));
                    }
                }
                Err(e) => problems.push(format!("{}: {}", choice.label, e.message)),
            }
        }
        if !problems.is_empty() {
            self.error = Some(problems.join("; "));
        }
        if added > 0 {
            self.set_notice(format!("Indexing {added} folder(s)"));
        }
        self.refresh();
        if !self.roots.is_empty() {
            self.show_dashboard();
            self.maybe_offer();
        }
    }

    pub fn rescan(&mut self, root: RootId) {
        if self.report(self.app.request_rescan(root)).is_some() {
            self.set_notice("Rescan queued");
        }
        self.refresh();
    }

    /// Forget a folder's index data (files on disk are untouched).
    pub fn remove_root(&mut self, root: RootId) {
        if self.report(self.app.remove_root(root)).is_some() {
            self.set_notice("Folder removed from the index; your files were not touched");
        }
        if self.root_filter == Some(root) {
            self.root_filter = None;
        }
        self.items.clear();
        self.selected = None;
        self.refresh();
        self.reload();
        if self.roots.is_empty() {
            self.view = View::Setup;
        }
    }

    /// Footer text on the left.
    #[must_use]
    pub fn status_text(&self) -> String {
        if let Some(e) = &self.health.last_error {
            return format!("Indexing problem: {e}");
        }
        if self.app.is_paused() {
            return "Indexing paused".into();
        }
        if let Some((n, at)) = &self.notice
            && at.elapsed() < NOTICE_FOR
        {
            return n.clone();
        }
        if let Some(id) = self.health.scanning {
            let name = self
                .roots
                .iter()
                .find(|r| r.id == id)
                .map_or("a folder", |r| r.display_name.as_str());
            return format!(
                "Indexing {name}: {} files seen so far",
                self.health.scan_discovered
            );
        }
        if let Some(ocr) = self
            .health
            .reading
            .as_deref()
            .filter(|s| s.starts_with("OCR · "))
        {
            return ocr.to_owned();
        }
        if self.health.documents_pending > 0 {
            let left = self.health.documents_pending;
            let done = self.health.reading_done;
            return match &self.health.reading {
                Some(name) if done > 0 => {
                    // `left` still counts the document being read.
                    let total = (done - 1 + left).max(done);
                    format!(
                        "Reading document {} of {}: {name}",
                        group_digits(done),
                        group_digits(total)
                    )
                }
                Some(name) => format!("Reading documents ({} left): {name}", group_digits(left)),
                None => format!("Reading documents: {} waiting", group_digits(left)),
            };
        }
        if self.health.queued > 0 {
            return format!("{} folder scan(s) waiting", self.health.queued);
        }
        if self.roots.is_empty() {
            "Choose folders to index".into()
        } else {
            "Index up to date".into()
        }
    }

    /// Search-by-meaning state for the right side of the status bar, and
    /// whether work is under way (for a spinner). `None` when this build
    /// has no semantic search.
    pub fn semantic_badge(&self) -> Option<(String, bool)> {
        let s = &self.semantic;
        let (text, busy) = match &s.state {
            SemanticState::Unavailable => return None,
            SemanticState::Off => ("Search by meaning: off".to_owned(), false),
            SemanticState::Downloading { done, total } => (
                format!(
                    "Search by meaning: downloading {}",
                    download_progress(*done, *total)
                ),
                true,
            ),
            SemanticState::Loading if self.health.documents_pending > 0 => (
                "Search by meaning: starts after document reading".to_owned(),
                true,
            ),
            SemanticState::Loading => ("Search by meaning: loading model".to_owned(), true),
            SemanticState::Failed(_) => {
                ("Search by meaning: problem, see Settings".to_owned(), false)
            }
            SemanticState::Ready if s.pending > 0 => {
                let total = s.pending + s.embedded;
                let pct = (s.embedded * 100).checked_div(total).unwrap_or(0);
                let text = match &s.current_file {
                    Some(name) => format!("Search by meaning: indexing {pct}%: {name}"),
                    None => format!("Search by meaning: indexing {pct}%"),
                };
                (text, true)
            }
            SemanticState::Ready => ("Search by meaning: ready".to_owned(), false),
        };
        Some((text, busy))
    }
}

/// `1583` → `"1,583"`, for counts in the status bar.
fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use trantor_app::MockApp;

    fn state() -> DesktopState<MockApp> {
        DesktopState::with_suggestions(MockApp::with_sample_data(), Vec::new())
    }

    #[test]
    fn opens_on_dashboard_with_counts_when_roots_exist() {
        let s = state();
        assert_eq!(s.view, View::Dashboard);
        assert_eq!(s.counts.sheets, 2, "the missing 2019 budget is not counted");
        assert!(!s.recent.is_empty());
    }

    #[test]
    fn tabs_remember_match_options() {
        let mut s = state();
        for case in [false, true] {
            s.options.match_case = case;
            s.query = "budget".into();
            s.run_search();
            s.open_results(s.chat.len() - 1, SearchSection::Names, None);
        }
        assert_eq!(s.tabs.len(), 2);
        assert!(!s.tabs[0].plan.options.match_case);
        assert!(s.tabs[1].plan.options.match_case);
    }

    #[test]
    fn search_adds_a_turn_with_counts_per_section() {
        let mut s = state();
        s.query = "budget".into();
        s.run_search();
        assert_eq!(s.view, View::Search);
        assert!(s.query.is_empty(), "composer cleared after sending");
        assert_eq!(s.chat.len(), 1);
        let turn = &s.chat[0];
        assert_eq!(turn.query, "budget");
        assert_eq!(turn.scope, "all folders");
        let o = turn.result.as_ref().expect("overview");
        assert_eq!(
            o.section(SearchSection::Names)
                .expect("names")
                .counts
                .sheets,
            2
        );
        // Empty composer: nothing is added.
        s.query = "   ".into();
        s.run_search();
        assert_eq!(s.chat.len(), 1);
    }

    #[test]
    fn card_opens_a_tab_with_list_and_keyboard_moves() {
        let mut s = state();
        s.query = "budget".into();
        s.run_search();
        s.open_results(0, SearchSection::Names, Some(FileCategory::Sheets));
        assert_eq!(s.tabs.len(), 1);
        let id = s.tabs[0].id;
        assert_eq!(s.view, View::Results(id));
        assert!(s.view.is_list());
        assert_eq!(s.tabs[0].title(), "budget · Names · Sheets");
        assert_eq!(s.items.len(), 2);
        assert_eq!(s.selected, Some(0));
        assert_eq!(s.items[0].folder, "finance");
        s.select_next();
        s.select_next();
        assert_eq!(s.selected, Some(1), "clamped at end");
        // Same card again: the existing tab, selection kept.
        s.show_search();
        s.open_results(0, SearchSection::Names, Some(FileCategory::Sheets));
        assert_eq!(s.tabs.len(), 1);
        assert_eq!(s.selected, Some(1));
        // Another card: a second tab.
        s.open_results(0, SearchSection::Names, None);
        assert_eq!(s.tabs.len(), 2);
        let second = s.tabs[1].id;
        s.close_tab(second);
        assert_eq!(s.view, View::Results(id), "neighbour shown after close");
        s.close_tab(id);
        assert_eq!(s.view, View::Search);
        assert!(s.items.is_empty());
    }

    #[test]
    fn escape_clears_composer_then_leaves_tabs() {
        let mut s = state();
        s.query = "budget".into();
        s.run_search();
        s.open_results(0, SearchSection::Names, None);
        s.cancel();
        assert_eq!(s.view, View::Search, "Esc in a tab goes back to search");
        s.query = "half typed".into();
        s.cancel();
        assert_eq!(s.view, View::Search);
        assert!(s.query.is_empty());
        assert!(s.error.is_none());
        s.show_category(FileCategory::Images);
        s.cancel();
        assert_eq!(s.view, View::Dashboard);
    }

    #[test]
    fn category_click_lists_its_files() {
        let mut s = state();
        s.show_category(FileCategory::Images);
        assert_eq!(s.view, View::Category(FileCategory::Images));
        assert_eq!(s.items.len(), 1);
        assert_eq!(s.items[0].name, "site_visit_001.jpg");
        assert_eq!(s.selected, Some(0));
    }

    #[test]
    fn toggle_pause_round_trips() {
        let mut s = state();
        s.toggle_pause();
        assert!(s.app().is_paused());
        assert_eq!(s.status_text(), "Indexing paused");
        s.toggle_pause();
        assert!(!s.app().is_paused());
    }

    #[test]
    fn folders_window_counts_files_per_root() {
        let mut s = state();
        s.open_folders();
        assert!(s.folders_open);
        let id = s.roots[0].id;
        assert_eq!(s.root_files.get(&id), Some(&6), "missing file not counted");
    }

    #[test]
    fn duplicate_rows_are_numbered_by_set() {
        let s = state();
        let base = ListItem::from_record(
            s.app()
                .list_files(&BrowseRequest::default())
                .expect("list")
                .files[0]
                .clone(),
            &s.roots,
        );
        let rows = ["aa", "aa", "aa", "bb", "bb"]
            .into_iter()
            .enumerate()
            .map(|(i, h)| {
                let mut it = base.clone();
                it.file_id = FileId(i as i64);
                (it, Some(h.to_owned()))
            })
            .collect();
        let items = number_sets(rows);
        let sets: Vec<_> = items.iter().map(|i| (i.dup_set, i.dup_copies)).collect();
        assert_eq!(
            sets,
            [
                (Some(1), 3),
                (Some(1), 3),
                (Some(1), 3),
                (Some(2), 2),
                (Some(2), 2)
            ]
        );
        let mut s = s;
        s.items = items;
        s.selected = Some(3);
        let others: Vec<_> = s.other_copies().iter().map(|i| i.file_id).collect();
        assert_eq!(others, [FileId(4)]);
    }

    #[test]
    fn keeping_a_copy_offers_the_others_and_needs_a_confirm() {
        let mut s = state();
        let base = ListItem::from_record(
            s.app()
                .list_files(&BrowseRequest::default())
                .expect("list")
                .files[0]
                .clone(),
            &s.roots,
        );
        let rows = ["aa", "aa", "aa", "bb", "bb"]
            .into_iter()
            .enumerate()
            .map(|(i, h)| {
                let mut it = base.clone();
                it.file_id = FileId(i as i64);
                it.size_bytes = 10;
                it.state = FileState::Present;
                (it, Some(h.to_owned()))
            })
            .collect();
        s.items = number_sets(rows);
        s.view = View::Duplicates(None);
        s.selected = Some(1);
        s.plan_keep_selected();
        let plan = s.recycle_plan.clone().expect("plan");
        assert_eq!(plan.keep.file_id, FileId(1));
        let ids: Vec<_> = plan.remove.iter().map(|(i, _)| i.file_id).collect();
        assert_eq!(ids, [FileId(0), FileId(2)]);
        assert_eq!(plan.chosen(), (2, 20));
        // Untick one; the mock refuses to move anything and says so.
        s.recycle_plan.as_mut().expect("plan").remove[0].1 = false;
        assert_eq!(s.recycle_plan.as_ref().expect("plan").chosen(), (1, 10));
        s.confirm_recycle();
        assert!(s.recycle_plan.is_none());
        assert!(s.error.is_some(), "mock has no Recycle Bin");
        // A file without copies offers nothing.
        s.items.truncate(1);
        s.selected = Some(0);
        s.plan_keep_selected();
        assert!(s.recycle_plan.is_none());
    }

    #[test]
    fn duplicates_view_opens_even_when_empty() {
        let mut s = state();
        s.show_duplicates(Some(FileCategory::Images));
        assert_eq!(s.view, View::Duplicates(Some(FileCategory::Images)));
        assert!(s.items.is_empty());
        assert_eq!(s.dup_sets, 0);
        assert!(s.view.is_list());
        s.cancel();
        assert_eq!(s.view, View::Dashboard);
    }

    #[test]
    fn mock_cannot_add_folders_and_says_so() {
        let mut s = state();
        assert!(!s.add_folder(PathBuf::from("/tmp")));
        assert!(s.error.is_some());
    }

    /// Mock index plus a scripted semantic engine.
    struct Semantic {
        inner: MockApp,
        status: std::sync::Mutex<SemanticStatus>,
    }

    impl Semantic {
        fn set(&self, f: impl FnOnce(&mut SemanticStatus)) {
            f(&mut self.status.lock().expect("status lock"));
        }
    }

    impl AppCommands for Semantic {
        fn search(
            &self,
            r: &trantor_domain::SearchRequest,
        ) -> trantor_domain::TrantorResult<trantor_domain::SearchPage> {
            self.inner.search(r)
        }
        fn roots(&self) -> trantor_domain::TrantorResult<Vec<ScanRoot>> {
            self.inner.roots()
        }
        fn add_root(&self, p: &std::path::Path) -> trantor_domain::TrantorResult<ScanRoot> {
            self.inner.add_root(p)
        }
        fn remove_root(&self, id: RootId) -> trantor_domain::TrantorResult<()> {
            self.inner.remove_root(id)
        }
        fn category_counts(
            &self,
            r: Option<RootId>,
        ) -> trantor_domain::TrantorResult<CategoryCounts> {
            self.inner.category_counts(r)
        }
        fn list_files(
            &self,
            r: &BrowseRequest,
        ) -> trantor_domain::TrantorResult<trantor_app::BrowsePage> {
            self.inner.list_files(r)
        }
        fn duplicate_counts(
            &self,
            r: Option<RootId>,
        ) -> trantor_domain::TrantorResult<DuplicateCounts> {
            self.inner.duplicate_counts(r)
        }
        fn list_duplicates(
            &self,
            r: &BrowseRequest,
        ) -> trantor_domain::TrantorResult<trantor_app::DuplicatePage> {
            self.inner.list_duplicates(r)
        }
        fn index_health(&self) -> trantor_domain::TrantorResult<IndexHealth> {
            self.inner.index_health()
        }
        fn pause_indexing(&self) -> trantor_domain::TrantorResult<()> {
            self.inner.pause_indexing()
        }
        fn resume_indexing(&self) -> trantor_domain::TrantorResult<()> {
            self.inner.resume_indexing()
        }
        fn is_paused(&self) -> bool {
            self.inner.is_paused()
        }
        fn request_rescan(&self, r: RootId) -> trantor_domain::TrantorResult<()> {
            self.inner.request_rescan(r)
        }
        fn semantic_status(&self) -> SemanticStatus {
            self.status.lock().expect("status lock").clone()
        }
        fn download_semantic_model(&self) -> trantor_domain::TrantorResult<()> {
            self.set(|s| {
                s.offer = false;
                s.state = SemanticState::Downloading {
                    done: 0,
                    total: 134 * 1024 * 1024,
                };
            });
            Ok(())
        }
        fn cancel_semantic_download(&self) {
            self.set(|s| s.state = SemanticState::Off);
        }
        fn dismiss_semantic_offer(&self) -> trantor_domain::TrantorResult<()> {
            self.set(|s| s.offer = false);
            Ok(())
        }
        fn disable_semantic(&self) -> trantor_domain::TrantorResult<()> {
            self.set(|s| s.state = SemanticState::Off);
            Ok(())
        }
    }

    /// Mock index plus a scripted AI service.
    struct Ai {
        inner: MockApp,
        status: std::sync::Mutex<AiStatus>,
    }

    impl AppCommands for Ai {
        fn search(
            &self,
            r: &trantor_domain::SearchRequest,
        ) -> trantor_domain::TrantorResult<trantor_domain::SearchPage> {
            self.inner.search(r)
        }
        fn roots(&self) -> trantor_domain::TrantorResult<Vec<ScanRoot>> {
            self.inner.roots()
        }
        fn add_root(&self, p: &std::path::Path) -> trantor_domain::TrantorResult<ScanRoot> {
            self.inner.add_root(p)
        }
        fn remove_root(&self, id: RootId) -> trantor_domain::TrantorResult<()> {
            self.inner.remove_root(id)
        }
        fn category_counts(
            &self,
            r: Option<RootId>,
        ) -> trantor_domain::TrantorResult<CategoryCounts> {
            self.inner.category_counts(r)
        }
        fn list_files(
            &self,
            r: &BrowseRequest,
        ) -> trantor_domain::TrantorResult<trantor_app::BrowsePage> {
            self.inner.list_files(r)
        }
        fn duplicate_counts(
            &self,
            r: Option<RootId>,
        ) -> trantor_domain::TrantorResult<DuplicateCounts> {
            self.inner.duplicate_counts(r)
        }
        fn list_duplicates(
            &self,
            r: &BrowseRequest,
        ) -> trantor_domain::TrantorResult<trantor_app::DuplicatePage> {
            self.inner.list_duplicates(r)
        }
        fn index_health(&self) -> trantor_domain::TrantorResult<IndexHealth> {
            self.inner.index_health()
        }
        fn pause_indexing(&self) -> trantor_domain::TrantorResult<()> {
            self.inner.pause_indexing()
        }
        fn resume_indexing(&self) -> trantor_domain::TrantorResult<()> {
            self.inner.resume_indexing()
        }
        fn is_paused(&self) -> bool {
            self.inner.is_paused()
        }
        fn request_rescan(&self, r: RootId) -> trantor_domain::TrantorResult<()> {
            self.inner.request_rescan(r)
        }
        fn ai_status(&self) -> AiStatus {
            self.status.lock().expect("lock").clone()
        }
        fn test_ai(&self, _c: &AiConfig) -> trantor_domain::TrantorResult<()> {
            self.status.lock().expect("lock").test = AiTest::Passed("OK".into());
            Ok(())
        }
        fn save_ai(&self, c: &AiConfig) -> trantor_domain::TrantorResult<()> {
            let mut s = self.status.lock().expect("lock");
            s.configured = true;
            s.base_url = c.base_url.clone();
            s.model = c.model.clone();
            s.done = 1_234;
            s.host = "api.example.com".into();
            s.pending = 5;
            s.test = AiTest::Idle;
            Ok(())
        }
        fn set_ai_paused(&self, p: bool) -> trantor_domain::TrantorResult<()> {
            self.status.lock().expect("lock").paused = p;
            Ok(())
        }
    }

    #[test]
    fn settings_open_on_the_asked_tab() {
        let mut s = DesktopState::with_suggestions(MockApp::with_sample_data(), Vec::new());
        assert_eq!(s.settings_tab, SettingsTab::General);
        s.open_settings_at(SettingsTab::FileTypes);
        assert!(s.settings_open);
        assert_eq!(s.settings_tab, SettingsTab::FileTypes);
        s.settings_open = false;
        s.open_settings();
        assert_eq!(
            s.settings_tab,
            SettingsTab::FileTypes,
            "reopens where it was"
        );
    }

    #[test]
    fn reindex_everything_says_how_many_folders() {
        let mut s = DesktopState::with_suggestions(MockApp::with_sample_data(), Vec::new());
        let folders = s.app.roots().expect("roots").len();
        assert!(folders > 0);
        s.reindex_all();
        assert!(s.error.is_none());
        let (text, _) = s.notice.clone().expect("notice");
        assert!(
            text.starts_with(&format!("Reindexing {folders} folder")),
            "{text}"
        );
    }

    #[test]
    fn ai_save_needs_a_passed_test_of_the_same_values() {
        let app = Ai {
            inner: MockApp::with_sample_data(),
            status: std::sync::Mutex::new(AiStatus {
                available: true,
                ..AiStatus::default()
            }),
        };
        let mut s = DesktopState::with_suggestions(app, Vec::new());
        assert!(s.ai_form_open());
        assert_eq!(s.ai_status_text(), None);
        let badge = s.ai_badge().expect("badge when AI is in the build");
        assert_eq!(badge.text, "AI: not set up");
        assert!(!badge.configured);
        s.ai_input.base_url = "https://api.example.com/v1".into();
        s.ai_input.model = "m".into();
        assert!(!s.can_save_ai());
        s.save_ai();
        assert!(!s.ai.configured, "save without a test is refused");
        s.test_ai();
        assert!(s.can_save_ai());
        s.ai_input.model = "other".into();
        assert!(!s.can_save_ai() && s.ai_input_changed_since_test());
        s.ai_input.model = "m".into();
        s.ai_input.api_key = "sk-x".into();
        assert!(!s.can_save_ai(), "a different key needs a new test");
        s.test_ai();
        s.save_ai();
        assert!(s.ai.configured && !s.ai_form_open());
        assert!(s.ai_input.api_key.is_empty(), "key not kept in the form");
        assert_eq!(s.ai_status_text().as_deref(), Some("Summaries: 5 to go"));
        let badge = s.ai_badge().expect("badge");
        assert!(badge.configured);
        assert_eq!(
            badge.text,
            "AI: api.example.com \u{b7} m \u{b7} 1,234 summaries"
        );
        s.toggle_ai_pause();
        assert!(s.ai_status_text().is_some_and(|t| t.contains("paused")));
    }

    fn semantic_state() -> DesktopState<Semantic> {
        let app = Semantic {
            inner: MockApp::with_sample_data(),
            status: std::sync::Mutex::new(SemanticStatus {
                state: SemanticState::Off,
                offer: true,
                download_bytes: 134 * 1024 * 1024,
                ..SemanticStatus::default()
            }),
        };
        DesktopState::with_suggestions(app, Vec::new())
    }

    #[test]
    fn offer_pops_up_once_and_not_now_is_remembered() {
        let mut s = semantic_state();
        assert!(s.offer_open, "offer shows on launch when the app asks");
        s.close_offer();
        s.refresh();
        assert!(!s.offer_open, "closing keeps it shut for this session");
        assert!(s.semantic.offer, "but the dashboard banner still offers it");
        s.not_now();
        assert!(!s.semantic.offer);
        assert!(s.status_text().contains("Settings"));
    }

    #[test]
    fn download_shows_progress_then_ready_note_and_footer_backlog() {
        let mut s = semantic_state();
        s.download_model();
        assert!(matches!(
            s.semantic.state,
            SemanticState::Downloading { .. }
        ));
        assert_eq!(
            s.semantic_badge(),
            Some(("Search by meaning: downloading 0 of 134 MB".into(), true))
        );
        assert!(s.offer_open, "the offer shows the download");
        s.app().set(|st| st.state = SemanticState::Loading);
        s.refresh();
        assert!(!s.offer_open, "the offer closes once the download is done");
        s.health.documents_pending = 3;
        assert_eq!(
            s.semantic_badge(),
            Some((
                "Search by meaning: starts after document reading".into(),
                true
            ))
        );
        s.health.reading = Some("plan.docx".into());
        s.notice = None;
        assert_eq!(s.status_text(), "Reading documents (3 left): plan.docx");
        s.health.reading_done = 12;
        s.health.documents_pending = 1_572;
        assert_eq!(s.status_text(), "Reading document 12 of 1,583: plan.docx");
        s.health.documents_pending = 3;
        s.health.reading_done = 0;
        s.health.documents_pending = 0;
        s.health.reading = None;
        assert_eq!(
            s.semantic_badge(),
            Some(("Search by meaning: loading model".into(), true))
        );
        assert!(!s.model_ready_note);
        s.app().set(|st| {
            st.state = SemanticState::Ready;
            st.embedded = 58;
            st.pending = 42;
        });
        s.refresh();
        assert!(s.model_ready_note);
        assert_eq!(s.status_text(), semantic_copy::READY_NOTICE);
        assert_eq!(
            s.semantic_badge(),
            Some(("Search by meaning: indexing 58%".into(), true))
        );
        s.semantic.current_file = Some("budget.xlsx".into());
        assert_eq!(
            s.semantic_badge(),
            Some(("Search by meaning: indexing 58%: budget.xlsx".into(), true))
        );
        s.app().set(|st| {
            st.embedded = 100;
            st.pending = 0;
        });
        s.refresh();
        assert_eq!(
            s.semantic_badge(),
            Some(("Search by meaning: ready".into(), false))
        );
        s.disable_semantic();
        assert_eq!(s.semantic.state, SemanticState::Off);
        assert_eq!(
            s.semantic_badge(),
            Some(("Search by meaning: off".into(), false))
        );
    }

    #[test]
    fn cancelled_download_shows_no_ready_note() {
        let mut s = semantic_state();
        s.download_model();
        s.cancel_download();
        s.app().set(|st| st.state = SemanticState::Ready);
        s.refresh();
        assert!(!s.model_ready_note);
    }

    #[test]
    fn own_model_folder_needs_a_path() {
        let mut s = semantic_state();
        s.use_model_folder();
        assert!(s.error.is_some());
        s.model_folder_input = "/models/mine".into();
        s.use_model_folder();
        // The scripted app has no folder support: the error is shown.
        assert!(
            s.error
                .as_deref()
                .is_some_and(|e| e.contains("not in this build"))
        );
    }

    #[test]
    fn mock_build_never_offers_semantic_search() {
        let s = state();
        assert!(!s.offer_open);
        assert_eq!(s.semantic.state, SemanticState::Unavailable);
        assert_eq!(s.semantic_badge(), None);
    }
}
