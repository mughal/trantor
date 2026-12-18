//! [`LocalApp`]: the real [`AppCommands`] implementation over the on-disk
//! index, with an optional background indexer thread.
//!
//! Scans are durable `ScanRoot` jobs in the storage job queue, so a scan
//! requested before the app closed runs again on the next start, and an
//! interrupted scan resumes its open generation. Pausing cancels the scan in
//! progress cooperatively; the job is re-queued and resumes on Resume.

use crate::browse::{BrowseOrder, BrowsePage, BrowseRequest, CategoryCounts, FileCategory};
use crate::dupes::DuplicateCounts;
use crate::scan::{RootWalker, ScanProgress, ScanReport, default_walker, scan_root};
use crate::{AppCommands, IndexHealth};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use trantor_domain::ports::{FileRepository, JobQueue, RootRepository, SearchRepository};
use trantor_domain::{
    CancelToken, ErrorKind, JobKind, JobRecord, NewRoot, RootId, RootState, ScanRoot, SearchPage,
    SearchRequest, TrantorError, TrantorResult,
};
use trantor_storage::{DuplicatePage, HashScope, HitSource, ListFilter, ListOrder, Store};

/// How long a leased scan job stays ours without a renewal.
const LEASE: Duration = Duration::from_secs(120);
const RENEW_EVERY: Duration = Duration::from_secs(30);
/// Priority of user-requested scans.
const SCAN_PRIORITY: i32 = 10;
/// Setting key remembering that the user paused indexing, so the next
/// start is paused too (until Resume).
pub const PAUSED_SETTING: &str = "indexing.paused";

/// Options for [`LocalApp::open_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalOptions {
    /// Run queued scans on a background thread (the desktop app). The CLI
    /// leaves this off and scans in the foreground with [`LocalApp::scan_now`].
    pub background_indexer: bool,
}

impl Default for LocalOptions {
    fn default() -> Self {
        Self {
            background_indexer: true,
        }
    }
}

struct Current {
    root_id: RootId,
    cancel: CancelToken,
}

struct Shared {
    store: Store,
    walker: Box<dyn RootWalker>,
    paused: AtomicBool,
    #[cfg(all(windows, feature = "windows-documents", feature = "semantic"))]
    paddle: Arc<crate::paddle::Engine>,
    preview_settings: Mutex<crate::preview::Preferences>,
    restart_ocr: AtomicBool,
    shutdown: AtomicBool,
    current: Mutex<Option<Current>>,
    progress: Mutex<Arc<ScanProgress>>,
    last_error: Mutex<Option<String>>,
    /// Document being read by the indexer, for the status bar.
    reading: Mutex<Option<String>>,
    /// Documents started since the reading backlog was last empty, so the
    /// status bar can say "document N of M".
    reading_done: AtomicU64,
    wake_lock: Mutex<()>,
    wake: Condvar,
    owner: String,
    /// Files whose hash is being calculated on request.
    hashing: Mutex<Vec<trantor_domain::FileId>>,
    /// Sending duplicate copies to the Recycle Bin, or its outcome.
    recycle: Mutex<crate::RecycleStatus>,
    #[cfg(feature = "semantic")]
    semantic: Arc<crate::semantic::Engine>,
    /// Optional file-type model (downloaded on request).
    #[cfg(feature = "semantic")]
    filetypes: Arc<crate::filetype::model::Engine>,
    #[cfg(feature = "llm")]
    ai: Arc<crate::ai::Engine>,
}

impl Shared {
    fn notify(&self) {
        let _guard = self.wake_lock.lock();
        self.wake.notify_all();
    }

    fn sleep(&self, d: Duration) {
        if let Ok(guard) = self.wake_lock.lock() {
            let _ = self.wake.wait_timeout(guard, d);
        }
    }

    fn cancel_current(&self, root: Option<RootId>) {
        if let Ok(cur) = self.current.lock()
            && let Some(c) = cur.as_ref()
            && root.is_none_or(|r| r == c.root_id)
        {
            c.cancel.cancel();
        }
    }
}

/// Application commands over the real index.
pub struct LocalApp {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for LocalApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalApp")
            .field("store", &self.shared.store)
            .field("walker", &self.shared.walker.name())
            .field("background", &self.worker.is_some())
            .finish_non_exhaustive()
    }
}

impl LocalApp {
    /// Open the index at the per-user database path with a background indexer.
    pub fn open_default() -> TrantorResult<Self> {
        Self::open_with(&crate::paths::database_path()?, LocalOptions::default())
    }

    pub fn open_with(db: &Path, options: LocalOptions) -> TrantorResult<Self> {
        let denied = db.parent().map(Path::to_path_buf).into_iter().collect();
        Self::with_store(Store::open(db)?, default_walker(denied), options)
    }

    /// Build over an already open store and a chosen walker (tests).
    pub fn with_store(
        store: Store,
        walker: Box<dyn RootWalker>,
        options: LocalOptions,
    ) -> TrantorResult<Self> {
        Self::build(store, walker, options, None)
    }

    /// Like [`Self::with_store`] with an explicit API-key store (tests).
    #[cfg(feature = "llm")]
    pub fn with_key_store(
        store: Store,
        walker: Box<dyn RootWalker>,
        options: LocalOptions,
        keys: Box<dyn trantor_llm::secret::KeyStore>,
    ) -> TrantorResult<Self> {
        Self::build(store, walker, options, Some(keys))
    }

    fn build(
        store: Store,
        walker: Box<dyn RootWalker>,
        options: LocalOptions,
        #[cfg(feature = "llm")] keys: Option<Box<dyn trantor_llm::secret::KeyStore>>,
        #[cfg(not(feature = "llm"))] _keys: Option<()>,
    ) -> TrantorResult<Self> {
        #[cfg(feature = "llm")]
        let ai = Arc::new(crate::ai::Engine::new(
            &store,
            keys.unwrap_or_else(trantor_llm::secret::system_store),
        ));
        #[cfg(feature = "semantic")]
        let models_dir = store.path().map_or_else(
            || std::env::temp_dir().join("trantor-models"),
            crate::semantic::models_dir_for,
        );
        #[cfg(feature = "semantic")]
        let filetypes = Arc::new(crate::filetype::model::Engine::new(models_dir.clone()));
        #[cfg(feature = "semantic")]
        let semantic = Arc::new(crate::semantic::Engine::new(&store, models_dir.clone()));
        let start_paused = matches!(store.setting(PAUSED_SETTING), Ok(Some(_)));
        let preview_settings = Mutex::new(crate::preview::Preferences::load(&store)?);
        let shared = Arc::new(Shared {
            #[cfg(all(windows, feature = "windows-documents", feature = "semantic"))]
            paddle: crate::paddle::Engine::new(models_dir),
            preview_settings,
            restart_ocr: AtomicBool::new(true),
            #[cfg(feature = "semantic")]
            semantic,
            #[cfg(feature = "semantic")]
            filetypes,
            #[cfg(feature = "llm")]
            ai,
            store,
            walker,
            paused: AtomicBool::new(start_paused),
            shutdown: AtomicBool::new(false),
            current: Mutex::new(None),
            progress: Mutex::new(Arc::new(ScanProgress::default())),
            last_error: Mutex::new(None),
            reading: Mutex::new(None),
            reading_done: AtomicU64::new(0),
            wake_lock: Mutex::new(()),
            wake: Condvar::new(),
            owner: format!("trantor-{}", std::process::id()),
            hashing: Mutex::new(Vec::new()),
            recycle: Mutex::new(crate::RecycleStatus::Idle),
        });
        let worker = if options.background_indexer {
            recover_interrupted(&shared.store)?;
            // AI summaries run on their own thread: a slow service never
            // holds up indexing. Not joined on drop (a request in flight can
            // take minutes); it only reads and writes through the store.
            #[cfg(feature = "llm")]
            {
                let s = Arc::clone(&shared);
                std::thread::Builder::new()
                    .name("trantor-ai-summaries".into())
                    .spawn(move || ai_loop(&s))
                    .map_err(|e| TrantorError::internal(format!("start summaries: {e}")))?;
            }
            let s = Arc::clone(&shared);
            Some(
                std::thread::Builder::new()
                    .name("trantor-indexer".into())
                    .spawn(move || worker_loop(&s))
                    .map_err(|e| TrantorError::internal(format!("start indexer: {e}")))?,
            )
        } else {
            None
        };
        Ok(Self { shared, worker })
    }

    fn clear_recycle_status_force(&self) {
        if let Ok(mut st) = self.shared.recycle.lock() {
            *st = crate::RecycleStatus::Idle;
        }
    }

    #[must_use]
    pub fn store(&self) -> &Store {
        &self.shared.store
    }

    /// Name of the filesystem walker in use (shown by `doctor` and the UI).
    #[must_use]
    pub fn walker_name(&self) -> &'static str {
        self.shared.walker.name()
    }

    /// Scan one root in the calling thread (CLI). `progress` sees each batch.
    pub fn scan_now(
        &self,
        root: RootId,
        cancel: &CancelToken,
        on_batch: &(dyn Fn(u64) + Sync),
    ) -> TrantorResult<ScanReport> {
        let progress = ScanProgress::default();
        let tick = || on_batch(progress.discovered.load(Ordering::Relaxed));
        scan_root(
            &self.shared.store,
            self.shared.walker.as_ref(),
            root,
            cancel,
            &progress,
            &tick,
        )
    }

    /// Embed every chunk still waiting for a vector, in the calling thread
    /// (CLI). Loads the chosen model first; returns chunks embedded. Zero
    /// when semantic search is off or not compiled in.
    pub fn embed_now(&self, on_batch: &dyn Fn(u64)) -> TrantorResult<u64> {
        let mut total = 0u64;
        loop {
            let n = run_embedding(&self.shared)?;
            if n == 0 {
                return Ok(total);
            }
            total += u64::from(n);
            on_batch(total);
        }
    }

    /// Load the chosen semantic model in the calling thread, so the next
    /// search can use it (CLI). No-op when off or already loaded.
    pub fn prepare_semantic(&self) -> TrantorResult<()> {
        #[cfg(feature = "semantic")]
        self.shared.semantic.ensure_loaded(&self.shared.store)?;
        Ok(())
    }

    /// Last background indexing error, if any (cleared by the next success).
    #[must_use]
    pub fn last_error(&self) -> Option<String> {
        self.shared.last_error.lock().ok().and_then(|e| e.clone())
    }
}

impl LocalApp {
    #[cfg(all(windows, feature = "windows-documents", feature = "semantic"))]
    pub fn paddle(&self) -> &Arc<crate::paddle::Engine> {
        &self.shared.paddle
    }
    pub fn preview_settings(&self) -> crate::preview::Preferences {
        self.shared
            .preview_settings
            .lock()
            .map(|s| *s)
            .unwrap_or_default()
    }
    pub fn set_preview_settings(&self, prefs: crate::preview::Preferences) -> TrantorResult<()> {
        prefs.save(&self.shared.store)?;
        *self
            .shared
            .preview_settings
            .lock()
            .map_err(|_| TrantorError::internal("preview settings unavailable"))? = prefs;
        self.shared.restart_ocr.store(true, Ordering::Release);
        self.shared.notify();
        Ok(())
    }
    pub fn retry_ocr(&self) -> TrantorResult<()> {
        self.shared.store.retry_ocr()?;
        self.shared.restart_ocr.store(true, Ordering::Release);
        set_error(&self.shared, None);
        self.shared.notify();
        Ok(())
    }
    pub fn preview_task(
        &self,
        request: crate::preview::Request,
    ) -> impl FnOnce() -> Result<crate::preview::Output, String> + Send + use<> {
        let shared = self.shared.clone();
        move || {
            crate::preview::load(
                &shared.store,
                request,
                #[cfg(all(windows, feature = "windows-documents", feature = "semantic"))]
                &shared.paddle,
            )
        }
    }
}

impl Drop for LocalApp {
    fn drop(&mut self) {
        self.shared.shutdown.store(true, Ordering::Release);
        self.shared.cancel_current(None);
        self.shared.notify();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

/// Roots left `Scanning` by a crash or a killed process get their scan
/// queued again so it resumes.
fn recover_interrupted(store: &Store) -> TrantorResult<()> {
    for root in store.roots()? {
        if root.state == RootState::Scanning {
            store.set_root_state(root.id, RootState::Paused)?;
            store.enqueue(&JobKind::ScanRoot { root_id: root.id }, SCAN_PRIORITY)?;
        }
    }
    Ok(())
}

fn worker_loop(shared: &Shared) {
    let mut after = 0;
    let mut next_poll = Instant::now();
    while !shared.shutdown.load(Ordering::Acquire) {
        if shared.paused.load(Ordering::Acquire) {
            // Paused means no indexing, but search by meaning should still
            // work on what is indexed: load the chosen model (no embedding).
            #[cfg(feature = "semantic")]
            if let Err(e) = shared.semantic.ensure_loaded(&shared.store) {
                set_error(shared, Some(e.to_string()));
            }
            shared.sleep(Duration::from_millis(500));
            continue;
        }
        match shared.store.lease(&shared.owner, LEASE) {
            Ok(Some(job)) => {
                run_job(shared, job);
                shared.restart_ocr.store(true, Ordering::Release);
            }
            // No scan waiting: extract document text first; once that is
            // done, check files for duplicates and embed text for semantic
            // search side by side (a long duplicate check must not hold up
            // search by meaning). A batch at a time, so a new scan request
            // or a pause is picked up quickly.
            Ok(None) => match run_extraction(shared).and_then(|n| {
                if n > 0 {
                    Ok(n)
                } else {
                    let n =
                        run_type_checks(shared)? + run_hashing(shared)? + run_embedding(shared)?;
                    if n > 0 {
                        return Ok(n);
                    }
                    if shared.restart_ocr.swap(false, Ordering::AcqRel) {
                        after = 0;
                        next_poll = Instant::now();
                    }
                    if Instant::now() < next_poll {
                        return Ok(0);
                    }
                    let done = run_ocr(shared, &mut after)?;
                    if done == 0 {
                        after = 0;
                        next_poll = Instant::now() + Duration::from_secs(60);
                    }
                    Ok(done)
                }
            }) {
                Ok(n) if n > 0 => {}
                Ok(_) => shared.sleep(Duration::from_secs(2)),
                Err(e) => {
                    set_error(shared, Some(e.to_string()));
                    shared.sleep(Duration::from_secs(5));
                }
            },
            Err(e) => {
                set_error(shared, Some(e.to_string()));
                shared.sleep(Duration::from_secs(5));
            }
        }
    }
}

fn run_ocr(shared: &Shared, after: &mut i64) -> TrantorResult<u32> {
    let prefs = || {
        shared
            .preview_settings
            .lock()
            .map(|s| *s)
            .unwrap_or_default()
    };
    let options = prefs();
    if !(options.images || options.scans) || !crate::preview::AVAILABLE {
        return Ok(0);
    }
    #[cfg(all(windows, feature = "windows-documents", feature = "semantic"))]
    if options.paddle && !matches!(shared.paddle.status(), crate::paddle::Status::Ready) {
        return Ok(0);
    }
    let Some(file) = shared
        .store
        .next_ocr_after(options.images, options.scans, *after)?
    else {
        return Ok(0);
    };
    let stop = || {
        shared.shutdown.load(Ordering::Acquire)
            || shared.paused.load(Ordering::Acquire)
            || prefs() != options
    };
    if stop() {
        return Ok(0);
    }
    if let Ok(mut label) = shared.reading.lock() {
        *label = Some(format!("OCR · {}", file.file_name()));
    }
    let work = crate::preview::index_ocr(
        &shared.store,
        &file,
        options,
        #[cfg(all(windows, feature = "windows-documents", feature = "semantic"))]
        &shared.paddle,
        &stop,
        |d| shared.sleep(d),
    );
    if !stop() {
        *after = file.id.0;
    }
    if let Ok(mut label) = shared.reading.lock() {
        *label = None;
    }
    work
}

fn run_extraction(shared: &Shared) -> TrantorResult<u32> {
    let stop = || shared.paused.load(Ordering::Acquire) || shared.shutdown.load(Ordering::Acquire);
    let on_file = |name: &str| {
        if let Ok(mut r) = shared.reading.lock() {
            *r = Some(name.to_owned());
        }
        shared.reading_done.fetch_add(1, Ordering::AcqRel);
    };
    let result = crate::content::extract_batch(&shared.store, &CancelToken::new(), &stop, &on_file);
    let processed = match &result {
        Ok(r) => r.processed(),
        Err(_) => 0,
    };
    // Keep the name and count between batches so the status bar does not
    // flicker; clear them once a pass finds nothing left to read.
    if processed == 0 {
        if let Ok(mut r) = shared.reading.lock() {
            *r = None;
        }
        shared.reading_done.store(0, Ordering::Release);
    }
    Ok(result?.processed())
}

/// Tell file types from content (first bytes; the optional model when it
/// is installed). A batch at a time.
fn run_type_checks(shared: &Shared) -> TrantorResult<u32> {
    let stop = || shared.paused.load(Ordering::Acquire) || shared.shutdown.load(Ordering::Acquire);
    #[cfg(feature = "semantic")]
    let model = shared.filetypes.get();
    #[cfg(feature = "semantic")]
    let model = model
        .as_deref()
        .map(|m| m as &dyn crate::filetype::TypeModel);
    #[cfg(not(feature = "semantic"))]
    let model = None;
    crate::filetype::check_batch(&shared.store, model, &stop)
}

fn run_hashing(shared: &Shared) -> TrantorResult<u32> {
    let stop = || shared.paused.load(Ordering::Acquire) || shared.shutdown.load(Ordering::Acquire);
    let scope = hash_scope(&shared.store);
    Ok(crate::dupes::hash_batch_in(&shared.store, scope, &stop)?.processed())
}

fn hash_scope(store: &Store) -> HashScope {
    if matches!(
        store.setting(crate::dupes::HASH_EVERY_FILE_SETTING),
        Ok(Some(_))
    ) {
        HashScope::Everything
    } else {
        HashScope::SameSizeOnly
    }
}

/// A search result for a file found by its hash.
fn hash_hit(f: trantor_domain::FileRecord) -> trantor_domain::SearchHit {
    trantor_domain::SearchHit {
        file_id: f.id,
        detected_type: f.detected_type,
        root_id: f.root_id,
        file_name: f.path.file_name().map_or_else(
            || f.display_path.clone(),
            |n| n.to_string_lossy().into_owned(),
        ),
        path: f.path,
        display_path: f.display_path,
        modified_at: f.modified_at,
        size_bytes: f.size_bytes,
        state: f.state,
        match_kind: trantor_domain::MatchKind::Hash,
        score: 1.0,
        chunk_id: None,
        excerpt: None,
        provenance: None,
    }
}

/// Results of a search for a SHA-256 (or for another kind of hash, which
/// Trantor does not keep: then an empty section that says so).
fn hash_overview(
    store: &Store,
    query: &str,
    roots: &[RootId],
) -> TrantorResult<crate::SearchOverview> {
    use crate::overview::{SectionSummary, TOP_FILES, count_hits, hit_languages};
    let query = query.trim().to_owned();
    let (hits, note, incomplete) = match crate::parse_sha256(&query) {
        Some(hash) => {
            let hits: Vec<_> = store
                .files_with_hash(&hash, roots)?
                .into_iter()
                .map(hash_hit)
                .collect();
            let cov = store.hash_coverage(roots)?;
            let note = (hits.is_empty() && cov.unhashed > 0).then(|| {
                let lead = format!(
                    "No file with this hash among the {} files whose hash is known. \
                     {} more files have no hash yet",
                    thousands(cov.hashed),
                    thousands(cov.unhashed),
                );
                if hash_scope(store) == HashScope::Everything {
                    format!("{lead}; they are being hashed now, so try again later.")
                } else {
                    format!(
                        "{lead}. To include them, turn on \"Hash every file\" in Settings, Indexing."
                    )
                }
            });
            (hits, note, cov.unhashed > 0)
        }
        None => {
            let kind = crate::other_hash_kind(&query).unwrap_or("other");
            (
                Vec::new(),
                Some(format!(
                    "This looks like an {kind} hash. Trantor keeps SHA-256 hashes (64 characters), \
                     so it can only search for those."
                )),
                false,
            )
        }
    };
    let top = hits
        .iter()
        .take(TOP_FILES)
        .map(|h| crate::TopFile {
            hit: h.clone(),
            times: None,
        })
        .collect();
    Ok(crate::SearchOverview {
        query,
        sections: vec![SectionSummary {
            section: crate::SearchSection::Hash,
            counts: count_hits(&hits),
            languages: hit_languages(&hits),
            capped: false,
            unavailable: note,
            top,
        }],
        index_incomplete: incomplete,
    })
}

/// 12,345.
fn thousands(n: u64) -> String {
    let d = n.to_string();
    let mut out = String::with_capacity(d.len() + d.len() / 3);
    for (i, c) in d.chars().enumerate() {
        if i > 0 && (d.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A query that is a hash, not words to look for.
fn is_hash_query(query: &str) -> bool {
    crate::parse_sha256(query).is_some() || crate::other_hash_kind(query).is_some()
}

/// Storage filter for a root and dashboard category.
fn filter_for(root: Option<RootId>, category: Option<FileCategory>) -> ListFilter {
    let mut filter = ListFilter {
        root,
        ..ListFilter::default()
    };
    match category {
        None => {}
        Some(FileCategory::Others) => {
            filter.exclude_extensions = FileCategory::all_known_extensions();
        }
        Some(c) => {
            filter.extensions = Some(c.extensions().iter().map(|e| (*e).to_owned()).collect());
        }
    }
    filter
}

/// The "by meaning" section: counts of the best matches when a model is
/// loaded, otherwise why it is not available.
#[cfg_attr(not(feature = "semantic"), allow(unused_variables, unused_mut))]
fn meaning_summary(shared: &Shared, req: &SearchRequest) -> crate::SectionSummary {
    let mut out = crate::SectionSummary {
        section: crate::SearchSection::Meaning,
        counts: CategoryCounts::default(),
        capped: false,
        unavailable: Some("Search by meaning is not in this build".into()),
        top: Vec::new(),
        languages: Vec::new(),
    };
    #[cfg(feature = "semantic")]
    {
        use crate::SemanticState;
        match shared.semantic.meaning_only(&shared.store, req) {
            Some(Ok(page)) => {
                out.capped = page.hits.len() as u64 >= u64::from(req.limit);
                out.counts = crate::overview::count_hits(&page.hits);
                out.languages = crate::overview::hit_languages(&page.hits);
                out.top = page
                    .hits
                    .iter()
                    .take(crate::overview::TOP_FILES)
                    .map(|h| crate::TopFile {
                        hit: h.clone(),
                        times: None,
                    })
                    .collect();
                out.unavailable = None;
            }
            Some(Err(e)) => {
                out.unavailable = Some(format!("Search by meaning failed: {}", e.message))
            }
            None => {
                out.unavailable = Some(
                    match shared.semantic.status(&shared.store).state {
                        SemanticState::Downloading { .. } => "The search model is downloading",
                        SemanticState::Loading => "The search model is getting ready",
                        SemanticState::Failed(_) => "Search by meaning has a problem; see Settings",
                        _ => "Search by meaning is off; turn it on in Settings",
                    }
                    .into(),
                );
            }
        }
    }
    out
}

fn check_limit(limit: u32) -> TrantorResult<()> {
    if limit == 0 || limit > SearchRequest::MAX_LIMIT {
        return Err(TrantorError::new(
            ErrorKind::InvalidInput,
            format!("limit must be 1..={}", SearchRequest::MAX_LIMIT),
        ));
    }
    Ok(())
}

#[cfg(feature = "semantic")]
fn run_embedding(shared: &Shared) -> TrantorResult<u32> {
    shared.semantic.step(&shared.store)
}

#[cfg(not(feature = "semantic"))]
fn run_embedding(_shared: &Shared) -> TrantorResult<u32> {
    Ok(0)
}

fn set_error(shared: &Shared, e: Option<String>) {
    if let Ok(mut slot) = shared.last_error.lock() {
        *slot = e;
    }
}

fn run_job(shared: &Shared, job: JobRecord) {
    let store = &shared.store;
    let owner = shared.owner.as_str();
    let JobKind::ScanRoot { root_id } = job.kind else {
        // Content, embedding and hashing jobs arrive in later phases; never
        // report them as succeeded.
        let _ = store.cancel(job.id);
        return;
    };
    let cancel = CancelToken::new();
    let progress = Arc::new(ScanProgress::default());
    if let Ok(mut p) = shared.progress.lock() {
        *p = Arc::clone(&progress);
    }
    if let Ok(mut cur) = shared.current.lock() {
        *cur = Some(Current {
            root_id,
            cancel: cancel.clone(),
        });
    }
    // A pause between lease and registration must still stop the scan.
    if shared.paused.load(Ordering::Acquire) || shared.shutdown.load(Ordering::Acquire) {
        cancel.cancel();
    }
    let last_renew = Mutex::new(Instant::now());
    let renew = || {
        if let Ok(mut t) = last_renew.lock()
            && t.elapsed() >= RENEW_EVERY
        {
            *t = Instant::now();
            if store.renew_lease(job.id, owner, LEASE).is_err() {
                // Someone else owns the job now; stop rather than race them.
                cancel.cancel();
            }
        }
    };
    let result = scan_root(
        store,
        shared.walker.as_ref(),
        root_id,
        &cancel,
        &progress,
        &renew,
    );
    if let Ok(mut cur) = shared.current.lock() {
        *cur = None;
    }
    match result {
        Ok(report) if report.summary.completed => {
            set_error(shared, None);
            let _ = store.complete(job.id, owner);
        }
        Ok(_) => {
            // Paused, shut down or removed: queue a rerun (resumes the open
            // generation), unless the root is gone.
            if store.root(root_id).is_ok() {
                let _ = store.enqueue(&job.kind, SCAN_PRIORITY);
            }
            let _ = store.complete(job.id, owner);
        }
        Err(e) if e.kind == ErrorKind::NotFound => {
            let _ = store.complete(job.id, owner);
        }
        Err(e) => {
            set_error(shared, Some(e.to_string()));
            let _ = store.fail(job.id, owner, &e);
        }
    }
}

/// Keyword (+ meaning when a model is ready) search, plus files whose AI
/// summary matches, placed before path-only matches.
fn search_shared(shared: &Shared, request: &SearchRequest) -> TrantorResult<SearchPage> {
    let store = &shared.store;
    let keyword = |r: &SearchRequest| store.find(r, &CancelToken::new());
    #[cfg(feature = "semantic")]
    let mut page = shared.semantic.search(store, request, &keyword)?;
    #[cfg(not(feature = "semantic"))]
    let mut page = keyword(request)?;
    if request.mode != trantor_domain::SearchMode::Filename && request.offset == 0 {
        let extra: Vec<_> = store
            .search_summaries(request, false, request.limit.min(50))?
            .into_iter()
            .filter(|h| !page.hits.iter().any(|x| x.file_id == h.file_id))
            .collect();
        if !extra.is_empty() {
            let at = page
                .hits
                .iter()
                .position(|h| h.match_kind == trantor_domain::MatchKind::Path)
                .unwrap_or(page.hits.len());
            page.total = page.total.map(|t| t + extra.len() as u64);
            page.hits.splice(at..at, extra);
            page.hits.truncate(request.limit as usize);
        }
    }
    Ok(page)
}

/// The store of a [`Shared`], owned (for the question thread).
#[cfg(feature = "llm")]
struct SharedStore(Arc<Shared>);

#[cfg(feature = "llm")]
impl std::ops::Deref for SharedStore {
    type Target = Store;
    fn deref(&self) -> &Store {
        &self.0.store
    }
}

#[cfg(feature = "llm")]
fn ai_loop(shared: &Shared) {
    while !shared.shutdown.load(Ordering::Acquire) {
        if shared.paused.load(Ordering::Acquire) {
            shared.sleep(Duration::from_secs(1));
            continue;
        }
        match shared.ai.summarize_one(&shared.store) {
            Ok(true) => {}
            Ok(false) => shared.sleep(Duration::from_secs(3)),
            Err(_) => shared.sleep(Duration::from_secs(10)),
        }
    }
}

impl AppCommands for LocalApp {
    fn search(&self, request: &SearchRequest) -> TrantorResult<SearchPage> {
        search_shared(&self.shared, request)
    }

    #[cfg(feature = "llm")]
    fn ai_status(&self) -> crate::AiStatus {
        self.shared.ai.status(&self.shared.store)
    }

    #[cfg(feature = "llm")]
    fn test_ai(&self, config: &crate::AiConfig) -> TrantorResult<()> {
        self.shared.ai.start_test(config)
    }

    #[cfg(feature = "llm")]
    fn save_ai(&self, config: &crate::AiConfig) -> TrantorResult<()> {
        self.shared.ai.save(&self.shared.store, config)?;
        self.shared.notify();
        Ok(())
    }

    #[cfg(feature = "llm")]
    fn remove_ai(&self, forget_summaries: bool) -> TrantorResult<()> {
        self.shared.ai.remove(&self.shared.store, forget_summaries)
    }

    #[cfg(feature = "llm")]
    fn set_ai_paused(&self, paused: bool) -> TrantorResult<()> {
        self.shared.ai.set_paused(&self.shared.store, paused)?;
        self.shared.notify();
        Ok(())
    }

    #[cfg(feature = "llm")]
    fn retry_ai_failures(&self) -> TrantorResult<()> {
        self.shared.ai.retry_failures(&self.shared.store)?;
        self.shared.notify();
        Ok(())
    }

    #[cfg(feature = "llm")]
    fn ask_ai(&self, question: &str, roots: &[RootId]) -> TrantorResult<()> {
        let shared = Arc::clone(&self.shared);
        let search = Arc::new(move |r: &SearchRequest| search_shared(&shared, r).map(|p| p.hits));
        self.shared.ai.start_ask(
            SharedStore(Arc::clone(&self.shared)),
            question,
            roots,
            search,
        )
    }

    #[cfg(feature = "llm")]
    fn clear_ai_answer(&self) {
        self.shared.ai.clear_answer();
    }

    #[cfg(feature = "llm")]
    fn file_summary(
        &self,
        file: trantor_domain::FileId,
    ) -> TrantorResult<Option<crate::FileSummary>> {
        self.shared.ai.file_summary(&self.shared.store, file)
    }

    fn roots(&self) -> TrantorResult<Vec<ScanRoot>> {
        self.shared.store.roots()
    }

    fn add_root(&self, path: &Path) -> TrantorResult<ScanRoot> {
        let path = std::path::absolute(path)?;
        if !path.is_dir() {
            return Err(TrantorError::new(
                ErrorKind::NotFound,
                format!("{} is not a folder", path.display()),
            ));
        }
        let (kind, volume) = trantor_fs::inspect_root(&path)?;
        let mut root = NewRoot::new(path);
        root.kind = kind;
        root.volume = volume;
        self.shared.store.add_root(root)
    }

    fn remove_root(&self, id: RootId) -> TrantorResult<()> {
        self.shared.cancel_current(Some(id));
        self.shared.store.forget_root(id)
    }

    fn category_counts(&self, root: Option<RootId>) -> TrantorResult<CategoryCounts> {
        let rows = self.shared.store.extension_counts(root)?;
        Ok(CategoryCounts::from_extension_counts(&rows))
    }

    fn code_languages(&self, root: Option<RootId>) -> TrantorResult<Vec<(String, u64)>> {
        let rows = self.shared.store.extension_counts(root)?;
        Ok(crate::browse::language_counts(&rows))
    }

    fn file_type_status(&self) -> crate::FileTypeStatus {
        #[cfg(feature = "semantic")]
        {
            self.shared.filetypes.status(&self.shared.store)
        }
        #[cfg(not(feature = "semantic"))]
        {
            let c = self
                .shared
                .store
                .kind_counts(crate::filetype::SIGNATURE_CHECK)
                .unwrap_or_default();
            crate::FileTypeStatus {
                checked: c.checked,
                pending: c.pending,
                by_signature: c.by_signature,
                by_magika: c.by_magika,
                ..Default::default()
            }
        }
    }

    #[cfg(feature = "semantic")]
    fn download_file_type_model(&self) -> TrantorResult<()> {
        self.shared.filetypes.start_download()?;
        self.shared.notify();
        Ok(())
    }

    #[cfg(feature = "semantic")]
    fn cancel_file_type_download(&self) {
        self.shared.filetypes.cancel_download();
    }

    #[cfg(feature = "semantic")]
    fn redownload_file_type_model(&self) -> TrantorResult<()> {
        self.shared.filetypes.redownload()?;
        self.shared.notify();
        Ok(())
    }

    #[cfg(feature = "semantic")]
    fn redownload_semantic_model(&self) -> TrantorResult<()> {
        self.shared.semantic.redownload()?;
        self.shared.notify();
        Ok(())
    }

    fn data_location(&self) -> Option<std::path::PathBuf> {
        self.shared
            .store
            .path()
            .and_then(|p| p.parent().map(Path::to_path_buf))
    }

    fn reindex_all(&self) -> TrantorResult<usize> {
        let store = &self.shared.store;
        store.requeue_extraction(trantor_extract::SUPPORTED_EXTENSIONS)?;
        store.reset_kind_checks()?;
        let roots = store.roots()?;
        for r in &roots {
            self.request_rescan(r.id)?;
        }
        self.shared.notify();
        Ok(roots.len())
    }

    fn detected_type(&self, file: trantor_domain::FileId) -> TrantorResult<Option<(String, bool)>> {
        Ok(self.shared.store.file_kind(file)?.map(|(k, src)| {
            (
                crate::filetype::describe(&k),
                src == trantor_storage::KindSource::Magika,
            )
        }))
    }

    fn file_hash(&self, file: trantor_domain::FileId) -> TrantorResult<crate::HashLookup> {
        use crate::HashLookup;
        use trantor_domain::{FileState, HashState};
        let store = &self.shared.store;
        let rec = store.file(file)?;
        if let HashState::Hashed(h) = &rec.content_hash {
            return Ok(HashLookup::Known(h.clone()));
        }
        if self.shared.hashing.lock().is_ok_and(|h| h.contains(&file)) {
            return Ok(HashLookup::Computing);
        }
        if store.hashable_file(file)?.is_none() {
            let why = match rec.state {
                FileState::Present if rec.size_bytes == 0 => "Empty file",
                FileState::Present => {
                    "Trantor does not open this file (for example a cloud-only file)"
                }
                FileState::Missing => "The file was not found in the last scan",
                FileState::Offline => "Its drive is not connected",
                FileState::Excluded => "The file is excluded from indexing",
                FileState::Unreadable => "The file could not be read",
            };
            return Ok(HashLookup::Unavailable(why.to_owned()));
        }
        if let Some(reason) = store.hash_failure(file)? {
            return Ok(HashLookup::Failed(reason));
        }
        Ok(HashLookup::NotYet)
    }

    fn compute_hash(&self, file: trantor_domain::FileId) -> TrantorResult<()> {
        let Some(rec) = self.shared.store.hashable_file(file)? else {
            return Err(TrantorError::new(
                ErrorKind::InvalidInput,
                "Trantor does not read this file",
            ));
        };
        {
            let mut busy = self
                .shared
                .hashing
                .lock()
                .map_err(|_| TrantorError::internal("hash list poisoned"))?;
            if busy.contains(&file) {
                return Ok(());
            }
            busy.push(file);
        }
        let shared = Arc::clone(&self.shared);
        let spawned = std::thread::Builder::new()
            .name("trantor-hash-one".into())
            .spawn(move || {
                let stop = || shared.shutdown.load(Ordering::Acquire);
                let store = &shared.store;
                match crate::dupes::hash_file(&rec, &stop) {
                    Ok(Some(h)) => {
                        let _ = store.save_hash(&rec, &h);
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let _ = store.mark_hash_failed(&rec, &e.message);
                    }
                }
                if let Ok(mut busy) = shared.hashing.lock() {
                    busy.retain(|f| *f != rec.id);
                }
            });
        if let Err(e) = spawned {
            if let Ok(mut busy) = self.shared.hashing.lock() {
                busy.retain(|f| *f != file);
            }
            return Err(TrantorError::internal(format!("start hashing: {e}")));
        }
        Ok(())
    }

    fn hash_every_file(&self) -> bool {
        hash_scope(&self.shared.store) == HashScope::Everything
    }

    fn set_hash_every_file(&self, on: bool) -> TrantorResult<()> {
        self.shared
            .store
            .set_setting(crate::dupes::HASH_EVERY_FILE_SETTING, on.then_some("1"))?;
        self.shared.notify();
        Ok(())
    }

    fn recycle_duplicates(
        &self,
        keep: trantor_domain::FileId,
        remove: &[trantor_domain::FileId],
    ) -> TrantorResult<()> {
        use crate::RecycleStatus;
        if remove.is_empty() {
            return Err(TrantorError::new(
                ErrorKind::InvalidInput,
                "No copies were chosen",
            ));
        }
        let total = u32::try_from(remove.len()).unwrap_or(u32::MAX);
        {
            let mut st = self
                .shared
                .recycle
                .lock()
                .map_err(|_| TrantorError::internal("recycle status poisoned"))?;
            if matches!(*st, RecycleStatus::Running { .. }) {
                return Err(TrantorError::new(
                    ErrorKind::Busy,
                    "Copies are already being moved to the Recycle Bin",
                ));
            }
            *st = RecycleStatus::Running { done: 0, total };
        }
        let shared = Arc::clone(&self.shared);
        let remove = remove.to_vec();
        std::thread::Builder::new()
            .name("trantor-recycle".into())
            .spawn(move || {
                let set = |s: RecycleStatus| {
                    if let Ok(mut st) = shared.recycle.lock() {
                        *st = s;
                    }
                };
                let progress = |done: u32| set(RecycleStatus::Running { done, total });
                let stop = || shared.shutdown.load(Ordering::Acquire);
                let to_bin = |p: &Path| trash::delete(p).map_err(|e| e.to_string());
                let out = crate::dupes::recycle_copies(
                    &shared.store,
                    keep,
                    &remove,
                    &to_bin,
                    &progress,
                    &stop,
                );
                set(match out {
                    Ok(r) => RecycleStatus::Done(r),
                    Err(e) => RecycleStatus::Failed(e.message),
                });
            })
            .map_err(|e| {
                self.clear_recycle_status_force();
                TrantorError::internal(format!("start recycling: {e}"))
            })?;
        Ok(())
    }

    fn recycle_status(&self) -> crate::RecycleStatus {
        self.shared
            .recycle
            .lock()
            .map(|s| s.clone())
            .unwrap_or_default()
    }

    fn clear_recycle_status(&self) {
        if let Ok(mut st) = self.shared.recycle.lock()
            && !matches!(*st, crate::RecycleStatus::Running { .. })
        {
            *st = crate::RecycleStatus::Idle;
        }
    }

    fn list_files(&self, request: &BrowseRequest) -> TrantorResult<BrowsePage> {
        check_limit(request.limit)?;
        let filter = filter_for(request.root, request.category);
        let order = match request.order {
            BrowseOrder::Recent => ListOrder::Recent,
            BrowseOrder::Name => ListOrder::Name,
            BrowseOrder::Largest => ListOrder::Largest,
        };
        let (files, total) =
            self.shared
                .store
                .list_files(&filter, order, request.offset, request.limit)?;
        Ok(BrowsePage { files, total })
    }

    fn duplicate_counts(&self, root: Option<RootId>) -> TrantorResult<DuplicateCounts> {
        let store = &self.shared.store;
        let mut counts = DuplicateCounts::from_rows(&store.duplicate_rows(root)?);
        counts.pending = store.pending_hash_count()?;
        Ok(counts)
    }

    fn list_duplicates(&self, request: &BrowseRequest) -> TrantorResult<DuplicatePage> {
        check_limit(request.limit)?;
        let filter = filter_for(request.root, request.category);
        self.shared
            .store
            .list_duplicates(&filter, request.offset, request.limit)
    }

    fn index_health(&self) -> TrantorResult<IndexHealth> {
        let store = &self.shared.store;
        let roots = store.roots()?;
        let cov = store.coverage(None)?;
        let jobs = store.job_counts()?;
        let docs = store.content_counts(trantor_extract::SUPPORTED_EXTENSIONS)?;
        let scanning = self
            .shared
            .current
            .lock()
            .ok()
            .and_then(|c| c.as_ref().map(|c| c.root_id));
        let scan_discovered = self
            .shared
            .progress
            .lock()
            .map(|p| p.discovered.load(Ordering::Relaxed))
            .unwrap_or(0);
        let never_scanned = roots
            .iter()
            .filter(|r| r.last_scan_completed_at.is_none())
            .count() as u64;
        Ok(IndexHealth {
            roots: u32::try_from(roots.len()).unwrap_or(u32::MAX),
            files_known: cov.total(),
            queued: jobs.queued + jobs.running,
            indexed: cov.present,
            skipped: cov.excluded,
            failed: jobs.failed,
            stale: cov.missing,
            inaccessible: cov.unreadable + cov.offline,
            unscanned_roots: never_scanned,
            scanning,
            scan_discovered: if scanning.is_some() {
                scan_discovered
            } else {
                0
            },
            last_error: self.last_error(),
            documents_pending: docs.pending,
            reading: self.shared.reading.lock().ok().and_then(|r| r.clone()),
            reading_done: self.shared.reading_done.load(Ordering::Acquire),
            documents_indexed: docs.extracted,
            documents_unreadable: docs.not_extracted,
            duplicates_pending: store.pending_hash_count()?,
        })
    }

    fn pause_indexing(&self) -> TrantorResult<()> {
        self.shared.paused.store(true, Ordering::Release);
        self.shared.notify();
        self.shared.cancel_current(None);
        // Remembered, so closing and reopening keeps indexing paused.
        self.shared.store.set_setting(PAUSED_SETTING, Some("1"))
    }

    fn resume_indexing(&self) -> TrantorResult<()> {
        self.shared.paused.store(false, Ordering::Release);
        self.shared.restart_ocr.store(true, Ordering::Release);
        self.shared.notify();
        self.shared.store.set_setting(PAUSED_SETTING, None)
    }

    fn search_overview(
        &self,
        query: &str,
        roots: &[RootId],
    ) -> TrantorResult<crate::SearchOverview> {
        self.planned_overview(&crate::SearchPlan::literal(query, roots))
    }

    fn spelling_hint(&self, plan: &crate::SearchPlan) -> TrantorResult<Option<String>> {
        self.shared
            .store
            .spelling_hint(&plan.request, plan.options, &CancelToken::new())
    }

    fn planned_overview(&self, plan: &crate::SearchPlan) -> TrantorResult<crate::SearchOverview> {
        use crate::overview::SectionSummary;
        use crate::{CategoryCounts, SearchSection};
        let req = &plan.request;
        let query = &req.query;
        let roots = &req.filters.roots;
        let store = &self.shared.store;
        if is_hash_query(query) {
            return hash_overview(store, query, roots);
        }
        let rows = store.count_by_extension_with(req, HitSource::Names, plan.options)?;
        let name_counts = CategoryCounts::from_extension_counts(&rows);
        let name_langs = crate::browse::language_counts(&rows);
        let mut top_req = req.clone();
        top_req.limit = crate::overview::TOP_FILES as u32;
        let names = store.find_from_with(
            &top_req,
            HitSource::Names,
            &[],
            &CancelToken::new(),
            plan.options,
        )?;
        let name_section = SectionSummary {
            section: SearchSection::Names,
            counts: name_counts,
            languages: name_langs,
            capped: false,
            unavailable: None,
            top: names
                .hits
                .into_iter()
                .map(|hit| crate::TopFile { hit, times: None })
                .collect(),
        };
        if query.is_empty() {
            return Ok(crate::SearchOverview {
                query: String::new(),
                sections: vec![name_section],
                index_incomplete: false,
            });
        }
        let literal = store.find_literal_with(&top_req, &[], &CancelToken::new(), plan.options)?;
        let text_counts = CategoryCounts::from_extension_counts(&literal.extensions);
        let text_langs = crate::browse::language_counts(&literal.extensions);

        let text_top = literal
            .page
            .hits
            .into_iter()
            .map(|hit| crate::TopFile {
                times: literal.occurrences.get(&hit.file_id).copied(),
                hit,
            })
            .collect();
        let mut sections = vec![
            name_section,
            SectionSummary {
                section: SearchSection::Content,
                counts: text_counts,
                languages: text_langs,
                capped: false,
                unavailable: None,
                top: text_top,
            },
        ];
        sections.push(meaning_summary(&self.shared, req));
        // Same coverage rule as ordinary search (scans, unread documents).
        let mut probe = req.clone();
        probe.limit = 1;
        let incomplete = store.find(&probe, &CancelToken::new())?.index_incomplete;
        Ok(crate::SearchOverview {
            query: req.query.clone(),
            sections,
            index_incomplete: incomplete,
        })
    }

    fn exact_matches(
        &self,
        file: trantor_domain::FileId,
        query: &str,
    ) -> TrantorResult<Option<crate::MatchCount>> {
        self.planned_matches(file, &crate::SearchPlan::literal(query, &[]))
    }

    fn planned_matches(
        &self,
        file: trantor_domain::FileId,
        plan: &crate::SearchPlan,
    ) -> TrantorResult<Option<crate::MatchCount>> {
        let chunks = self.shared.store.file_chunks(file)?;
        if chunks.is_empty() {
            return Ok(None);
        }
        let parts: Vec<_> = chunks
            .iter()
            .map(|(c, _)| (c.text.as_str(), &c.provenance))
            .collect();
        Ok(Some(crate::overview::matches_with(
            &plan.request.query,
            &parts,
            plan.options,
        )))
    }

    fn search_section(
        &self,
        query: &str,
        roots: &[RootId],
        section: crate::SearchSection,
        category: Option<FileCategory>,
    ) -> TrantorResult<SearchPage> {
        self.planned_section(&crate::SearchPlan::literal(query, roots), section, category)
    }

    fn planned_section(
        &self,
        plan: &crate::SearchPlan,
        section: crate::SearchSection,
        category: Option<FileCategory>,
    ) -> TrantorResult<SearchPage> {
        use crate::SearchSection;
        let query = &plan.request.query;
        let roots = &plan.request.filters.roots;
        let store = &self.shared.store;
        if section == SearchSection::Hash || is_hash_query(query) {
            let hits: Vec<_> = match crate::parse_sha256(query) {
                Some(hash) => store
                    .files_with_hash(&hash, roots)?
                    .into_iter()
                    .map(hash_hit)
                    .collect(),
                None => Vec::new(),
            };
            let page = SearchPage {
                total: Some(hits.len() as u64),
                hits,
                mode_used: trantor_domain::SearchMode::Keyword,
                index_incomplete: false,
            };
            return Ok(crate::overview::keep_category(page, category));
        }
        let mut req = plan.request.clone();
        let source = match section {
            // A hash search returned above.
            SearchSection::Names | SearchSection::Hash => HitSource::Names,
            SearchSection::Content => HitSource::Content,
            SearchSection::Meaning => {
                #[cfg(feature = "semantic")]
                if let Some(page) = self.shared.semantic.meaning_only(store, &req) {
                    return Ok(crate::overview::keep_category(page?, category));
                }
                return Ok(SearchPage {
                    hits: Vec::new(),
                    total: Some(0),
                    mode_used: trantor_domain::SearchMode::Semantic,
                    index_incomplete: false,
                });
            }
        };
        let mut exclude = Vec::new();
        match category {
            None => {}
            Some(FileCategory::Others) => exclude = FileCategory::all_known_extensions(),
            Some(c) => {
                if req.filters.extensions.is_empty() {
                    req.filters.extensions =
                        c.extensions().iter().map(|e| (*e).to_owned()).collect();
                } else {
                    req.filters
                        .extensions
                        .retain(|e| c.extensions().contains(&e.as_str()));
                    if req.filters.extensions.is_empty() {
                        return Ok(SearchPage {
                            hits: vec![],
                            total: Some(0),
                            mode_used: req.mode,
                            index_incomplete: false,
                        });
                    }
                }
            }
        }
        if source == HitSource::Content {
            return Ok(store
                .find_literal_with(&req, &exclude, &CancelToken::new(), plan.options)?
                .page);
        }
        store.find_from_with(&req, source, &exclude, &CancelToken::new(), plan.options)
    }

    fn is_paused(&self) -> bool {
        self.shared.paused.load(Ordering::Acquire)
    }

    #[cfg(feature = "semantic")]
    fn semantic_status(&self) -> crate::SemanticStatus {
        self.shared.semantic.status(&self.shared.store)
    }

    #[cfg(feature = "semantic")]
    fn download_semantic_model(&self) -> TrantorResult<()> {
        self.shared.semantic.start_download()?;
        self.shared.notify();
        Ok(())
    }

    #[cfg(feature = "semantic")]
    fn use_multilingual_model(&self) -> TrantorResult<()> {
        self.shared
            .semantic
            .start_builtin(&trantor_embed::catalog::MULTILINGUAL_E5)?;
        self.shared.notify();
        Ok(())
    }

    #[cfg(feature = "semantic")]
    fn cancel_semantic_download(&self) {
        self.shared.semantic.cancel_download();
    }

    #[cfg(feature = "semantic")]
    fn use_semantic_model_folder(&self, folder: &Path) -> TrantorResult<()> {
        self.shared.semantic.choose(
            &self.shared.store,
            Some(crate::semantic::ModelChoice::Folder {
                path: std::path::absolute(folder)?,
            }),
        )?;
        self.shared.notify();
        Ok(())
    }

    #[cfg(feature = "semantic")]
    fn dismiss_semantic_offer(&self) -> TrantorResult<()> {
        self.shared
            .store
            .set_setting(crate::semantic::OFFER_DISMISSED, Some("1"))
    }

    #[cfg(feature = "semantic")]
    fn disable_semantic(&self) -> TrantorResult<()> {
        self.shared.semantic.choose(&self.shared.store, None)
    }

    fn request_rescan(&self, root: RootId) -> TrantorResult<()> {
        self.shared.store.root(root)?;
        self.shared
            .store
            .enqueue(&JobKind::ScanRoot { root_id: root }, SCAN_PRIORITY)?;
        self.shared.notify();
        Ok(())
    }
}
