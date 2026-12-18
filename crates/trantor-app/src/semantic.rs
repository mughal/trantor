//! Semantic search engine of [`crate::LocalApp`] (Phase 3, feature
//! `semantic`).
//!
//! The chosen model is a setting in the index (`semantic.model`): off (the
//! default), the built-in BGE small English model, or a folder with the
//! user's own ONNX model. The model is loaded by the indexer thread, which
//! then embeds document chunks in small batches whenever no scan or text
//! extraction is waiting. Downloading the built-in model happens only when
//! the user asks for it, on its own thread.

use crate::{SemanticState, SemanticStatus};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use trantor_domain::ports::Embedder;
use trantor_domain::{
    CancelToken, ErrorKind, MatchKind, SearchHit, SearchMode, SearchPage, SearchRequest,
    TrantorError, TrantorResult,
};
use trantor_embed::{ModelConfig, OnnxEmbedder, catalog};
use trantor_storage::{NamespaceId, SemanticHit, Store};

/// Setting key holding the [`ModelChoice`] as JSON.
pub const SETTING: &str = "semantic.model";
/// Setting key set when the user dismissed the download offer.
pub const OFFER_DISMISSED: &str = "semantic.offer_dismissed";
/// Setting key set when the user turned search by meaning off, so a model
/// already on disk is not picked up again on the next launch.
pub const DISABLED: &str = "semantic.disabled";
/// Chunks embedded per batch.
const BATCH: u32 = 16;

/// Whether models run on ONNX Runtime (`onnxruntime.dll` next to the
/// program) or on tract, and why (`trantor-cli doctor`).
#[must_use]
pub fn onnx_runtime_status() -> String {
    trantor_embed::ort_status()
}

/// Which model the user picked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ModelChoice {
    Builtin { id: String },
    Folder { path: PathBuf },
}

struct Loaded {
    embedder: Arc<OnnxEmbedder>,
    ns: NamespaceId,
    min_similarity: f32,
}

#[derive(Default)]
struct Inner {
    choice: Option<ModelChoice>,
    /// Choice made by a finished download, not yet written to the index.
    unsaved: bool,
    loaded: Option<Arc<Loaded>>,
    failed: Option<String>,
}

/// Shared state; cheap to clone behind an `Arc`.
pub struct Engine {
    models_dir: PathBuf,
    inner: Mutex<Inner>,
    loading: AtomicBool,
    downloading: AtomicBool,
    dl_done: AtomicU64,
    dl_total: AtomicU64,
    dl_cancel: Mutex<Option<CancelToken>>,
    /// File whose text is being embedded, for the status bar.
    current_file: Mutex<Option<String>>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("models_dir", &self.models_dir)
            .finish_non_exhaustive()
    }
}

impl Engine {
    pub fn new(store: &Store, models_dir: PathBuf) -> Self {
        let mut choice: Option<ModelChoice> = store
            .setting(SETTING)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok());
        // The built-in model may already be on disk (an earlier download,
        // or copied in): use it without asking, unless the user turned
        // search by meaning off.
        let mut unsaved = false;
        let model = catalog::default_model();
        if choice.is_none()
            && !matches!(store.setting(DISABLED), Ok(Some(_)))
            && trantor_embed::download::is_on_disk(&models_dir, model)
        {
            choice = Some(ModelChoice::Builtin {
                id: model.id.to_owned(),
            });
            unsaved = true;
        }
        Self {
            models_dir,
            inner: Mutex::new(Inner {
                choice,
                unsaved,
                ..Inner::default()
            }),
            loading: AtomicBool::new(false),
            downloading: AtomicBool::new(false),
            dl_done: AtomicU64::new(0),
            dl_total: AtomicU64::new(0),
            dl_cancel: Mutex::new(None),
            current_file: Mutex::new(None),
        }
    }

    fn inner(&self) -> TrantorResult<std::sync::MutexGuard<'_, Inner>> {
        self.inner
            .lock()
            .map_err(|_| TrantorError::internal("semantic state poisoned"))
    }

    fn loaded(&self) -> Option<Arc<Loaded>> {
        self.inner().ok().and_then(|i| i.loaded.clone())
    }

    fn folder_for(&self, choice: &ModelChoice) -> TrantorResult<PathBuf> {
        match choice {
            ModelChoice::Folder { path } => Ok(path.clone()),
            ModelChoice::Builtin { id } => {
                let m = catalog::MODELS.iter().find(|m| m.id == id).ok_or_else(|| {
                    TrantorError::new(ErrorKind::Config, format!("unknown model {id}"))
                })?;
                Ok(trantor_embed::download::model_dir(&self.models_dir, m))
            }
        }
    }

    /// Current status for the UI.
    pub fn status(&self, store: &Store) -> SemanticStatus {
        let model = catalog::default_model();
        let mut st = SemanticStatus {
            state: SemanticState::Off,
            model_name: None,
            engine: None,
            download_bytes: model.download_size(),
            embedded: 0,
            pending: 0,
            current_file: None,
            offer: false,
            installed: trantor_embed::download::is_on_disk(&self.models_dir, model),
        };
        if !trantor_storage::vectors_available() {
            st.state = SemanticState::Unavailable;
            return st;
        }
        if self.downloading.load(Ordering::Acquire) {
            st.state = SemanticState::Downloading {
                done: self.dl_done.load(Ordering::Relaxed),
                total: self.dl_total.load(Ordering::Relaxed),
            };
            return st;
        }
        let Ok(inner) = self.inner() else {
            return st;
        };
        if let Some(e) = &inner.failed {
            st.state = SemanticState::Failed(e.clone());
            return st;
        }
        if let Some(l) = &inner.loaded {
            st.model_name = Some(l.embedder.config().display_name.clone());
            st.engine = Some(l.embedder.engine_name().to_owned());
            if let Ok(c) = store.embedding_counts(l.ns) {
                st.embedded = c.embedded;
                st.pending = c.pending;
            }
            if st.pending > 0 {
                st.current_file = self.current_file.lock().ok().and_then(|c| c.clone());
            }
            st.state = SemanticState::Ready;
        } else if inner.choice.is_some() {
            st.state = SemanticState::Loading;
        } else {
            // Nothing to offer when the model is already here: Settings
            // turns it on without a download.
            st.offer = !st.installed && !matches!(store.setting(OFFER_DISMISSED), Ok(Some(_)));
        }
        st
    }

    /// Choose a model (or none) and persist the choice. The indexer thread
    /// loads it.
    pub fn choose(&self, store: &Store, choice: Option<ModelChoice>) -> TrantorResult<()> {
        if let Some(c) = &choice {
            // Validate early so the user gets an error now, not later.
            ModelConfig::load_dir(&self.folder_for(c)?)?;
        }
        let json = choice
            .as_ref()
            .map(|c| serde_json::to_string(c).map_err(|e| TrantorError::internal(e.to_string())))
            .transpose()?;
        store.set_setting(SETTING, json.as_deref())?;
        store.set_setting(DISABLED, choice.is_none().then_some("1"))?;
        let mut inner = self.inner()?;
        inner.choice = choice;
        inner.unsaved = false;
        inner.loaded = None;
        inner.failed = None;
        Ok(())
    }

    /// Start downloading the built-in model on a new thread; it becomes the
    /// chosen model when the download verifies.
    pub fn start_download(self: &Arc<Self>) -> TrantorResult<()> {
        self.start_builtin(catalog::default_model())
    }

    pub(crate) fn start_builtin(
        self: &Arc<Self>,
        model: &'static catalog::BuiltinModel,
    ) -> TrantorResult<()> {
        if self.downloading.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        if trantor_embed::download::is_installed(&self.models_dir, model) {
            // Already here: use it, no network.
            self.downloading.store(false, Ordering::Release);
            let mut i = self.inner()?;
            i.choice = Some(ModelChoice::Builtin {
                id: model.id.to_owned(),
            });
            i.unsaved = true;
            i.loaded = None;
            i.failed = None;
            return Ok(());
        }
        self.dl_done.store(0, Ordering::Relaxed);
        self.dl_total
            .store(model.download_size(), Ordering::Relaxed);
        if let Ok(mut i) = self.inner() {
            i.failed = None;
        }
        let cancel = CancelToken::new();
        if let Ok(mut c) = self.dl_cancel.lock() {
            *c = Some(cancel.clone());
        }
        let me = Arc::clone(self);
        std::thread::Builder::new()
            .name("trantor-model-download".into())
            .spawn(move || {
                let progress = |done: u64, total: u64| {
                    me.dl_done.store(done, Ordering::Relaxed);
                    me.dl_total.store(total, Ordering::Relaxed);
                };
                let result = std::fs::create_dir_all(&me.models_dir)
                    .map_err(TrantorError::from)
                    .and_then(|()| {
                        trantor_embed::download::download(&me.models_dir, model, &progress, &cancel)
                    })
                    .and_then(|_| {
                        let mut i = me.inner()?;
                        i.choice = Some(ModelChoice::Builtin {
                            id: model.id.to_owned(),
                        });
                        i.unsaved = true;
                        i.loaded = None;
                        Ok(())
                    });
                if let Err(e) = result
                    && e.kind != ErrorKind::Cancelled
                    && let Ok(mut i) = me.inner()
                {
                    i.failed = Some(format!("download failed: {}", e.message));
                }
                me.downloading.store(false, Ordering::Release);
            })
            .map_err(|e| {
                self.downloading.store(false, Ordering::Release);
                TrantorError::internal(format!("start download: {e}"))
            })?;
        Ok(())
    }

    /// Delete the built-in model and download it again (the user pressed
    /// "Download again"). Search by meaning pauses until it is back.
    pub fn redownload(self: &Arc<Self>) -> TrantorResult<()> {
        if self.downloading.load(Ordering::Acquire) {
            return Ok(());
        }
        let model = catalog::default_model();
        if let Ok(mut i) = self.inner() {
            i.loaded = None;
        }
        let dir = trantor_embed::download::model_dir(&self.models_dir, model);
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

    /// Indexer step: load the chosen model if needed, then embed one batch.
    /// Returns how many chunks were embedded (0 = nothing to do).
    pub fn step(&self, store: &Store) -> TrantorResult<u32> {
        let unsaved = {
            let mut i = self.inner()?;
            let c = i.unsaved.then(|| i.choice.clone()).flatten();
            i.unsaved = false;
            c
        };
        if let Some(c) = unsaved {
            let json =
                serde_json::to_string(&c).map_err(|e| TrantorError::internal(e.to_string()))?;
            store.set_setting(SETTING, Some(&json))?;
            store.set_setting(DISABLED, None)?;
        }
        let loaded = match self.loaded() {
            Some(l) => l,
            None => match self.try_load(store)? {
                Some(l) => l,
                None => return Ok(0),
            },
        };
        let todo = store.chunks_to_embed(loaded.ns, BATCH)?;
        let name = match todo.first() {
            Some((h, _)) => store.chunk_file_name(h)?,
            None => None,
        };
        if let Ok(mut c) = self.current_file.lock() {
            *c = name;
        }
        if todo.is_empty() {
            return Ok(0);
        }
        let texts: Vec<String> = todo.iter().map(|(_, t)| t.clone()).collect();
        let vectors = loaded.embedder.embed_passages(&texts)?;
        let items: Vec<_> = todo.into_iter().map(|(h, _)| h).zip(vectors).collect();
        store.save_chunk_embeddings(loaded.ns, &items)?;
        Ok(u32::try_from(items.len()).unwrap_or(u32::MAX))
    }

    /// Load the chosen model now if it is not loaded (CLI; the desktop's
    /// indexer thread does this by itself).
    pub fn ensure_loaded(&self, store: &Store) -> TrantorResult<()> {
        if self.loaded().is_none() {
            self.try_load(store)?;
        }
        Ok(())
    }

    fn try_load(&self, store: &Store) -> TrantorResult<Option<Arc<Loaded>>> {
        let choice = {
            let inner = self.inner()?;
            if inner.failed.is_some() || self.downloading.load(Ordering::Acquire) {
                return Ok(None);
            }
            match &inner.choice {
                Some(c) => c.clone(),
                None => return Ok(None),
            }
        };
        if self.loading.swap(true, Ordering::AcqRel) {
            return Ok(None);
        }
        let result = (|| {
            if let ModelChoice::Builtin { id } = &choice
                && let Some(m) = catalog::MODELS.iter().find(|m| m.id == id)
                && !trantor_embed::download::is_installed(&self.models_dir, m)
                && trantor_embed::download::partial_is_complete(&self.models_dir, m)
            {
                // Downloaded earlier but never checked and moved into place
                // (closed at the last moment): finish from disk.
                trantor_embed::download::finish_from_disk(&self.models_dir, m)?;
            }
            let cfg = ModelConfig::load_dir(&self.folder_for(&choice)?)?;
            let min_similarity = cfg.min_similarity;
            let (id, version) = cfg.namespace_key();
            let embedder = OnnxEmbedder::load(cfg)?;
            let ns = store.text_namespace(&id, &version, embedder.dimension())?;
            Ok::<_, TrantorError>(Arc::new(Loaded {
                embedder: Arc::new(embedder),
                ns,
                min_similarity,
            }))
        })();
        self.loading.store(false, Ordering::Release);
        let mut inner = self.inner()?;
        if inner.choice.as_ref() != Some(&choice) {
            return Ok(None); // changed while loading
        }
        match result {
            Ok(l) => {
                inner.loaded = Some(Arc::clone(&l));
                Ok(Some(l))
            }
            Err(e) => {
                inner.failed = Some(format!("could not load the model: {}", e.message));
                Ok(None)
            }
        }
    }

    /// Matches by meaning only, or `None` while no model is loaded.
    pub fn meaning_only(
        &self,
        store: &Store,
        request: &SearchRequest,
    ) -> Option<TrantorResult<SearchPage>> {
        self.loaded()?;
        let mut req = request.clone();
        req.mode = SearchMode::Semantic;
        Some(self.search(store, &req, &|_| {
            Err(TrantorError::internal("keyword search not expected here"))
        }))
    }

    /// Hybrid or semantic search. `keyword` runs the keyword search for a
    /// request; it is used alone when no model is ready.
    pub fn search(
        &self,
        store: &Store,
        request: &SearchRequest,
        keyword: &dyn Fn(&SearchRequest) -> TrantorResult<SearchPage>,
    ) -> TrantorResult<SearchPage> {
        let loaded = match (request.mode, self.loaded()) {
            (SearchMode::Hybrid | SearchMode::Semantic, Some(l)) => l,
            _ => return keyword(request),
        };
        request.validate()?;
        let window = (request.offset + request.limit).min(SearchRequest::MAX_LIMIT);
        let q = loaded
            .embedder
            .embed_query(&semantic_query(&request.query))?;
        let sem = store.semantic_search(
            loaded.ns,
            &q,
            request,
            window as usize,
            loaded.min_similarity,
            &CancelToken::new(),
        )?;
        let sem: Vec<SearchHit> = sem.into_iter().map(to_hit).collect();
        let (hits, total, incomplete) = if request.mode == SearchMode::Semantic {
            let total = sem.len() as u64;
            (sem, total, false)
        } else {
            let mut kw_req = request.clone();
            kw_req.mode = SearchMode::Keyword;
            kw_req.offset = 0;
            kw_req.limit = window;
            let kw = keyword(&kw_req)?;
            let kw_total = kw.total.unwrap_or(kw.hits.len() as u64);
            let fused = trantor_search::fuse(kw.hits, sem);
            let total = (fused.len() as u64).max(kw_total);
            (fused, total, kw.index_incomplete)
        };
        let counts = store.embedding_counts(loaded.ns)?;
        Ok(SearchPage {
            hits: hits
                .into_iter()
                .skip(request.offset as usize)
                .take(request.limit as usize)
                .collect(),
            total: Some(total),
            mode_used: request.mode,
            index_incomplete: incomplete || counts.pending > 0,
        })
    }
}

/// Normalize only user input. Preserve model instructions and original passages.
fn semantic_query(query: &str) -> String {
    unicase::UniCase::new(query.trim()).to_folded_case()
}

#[test]
fn case_variants_reach_the_tokenizer_identically() {
    assert_eq!(
        semantic_query("  Straße Σς  "),
        semantic_query("STRASSE σΣ")
    );
    assert_ne!(semantic_query("résumé"), semantic_query("resume"));
}

fn to_hit(h: SemanticHit) -> SearchHit {
    SearchHit {
        detected_type: h.file.detected_type.clone(),
        file_id: h.file.id,
        root_id: h.file.root_id,
        path: h.file.path,
        display_path: h.file.display_path,
        file_name: h.file_name,
        modified_at: h.file.modified_at,
        size_bytes: h.file.size_bytes,
        state: h.file.state,
        match_kind: MatchKind::Semantic,
        score: h.similarity,
        chunk_id: Some(h.chunk_id),
        excerpt: Some(h.excerpt),
        provenance: Some(h.provenance),
    }
}

/// Models folder next to the database.
#[must_use]
pub fn models_dir_for(db: &Path) -> PathBuf {
    db.parent()
        .map_or_else(|| PathBuf::from("models"), |p| p.join("models"))
}
