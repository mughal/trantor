//! Optional AI service of [`crate::LocalApp`] (Phase 7, feature `llm`).
//!
//! - Settings: base URL and model live in the index settings
//!   (`ai.endpoint`); the API key lives in the OS credential store
//!   (Windows Credential Manager), never in the index.
//! - Settings can only be saved after a successful connection test of the
//!   exact same values.
//! - Summaries: a background thread takes one file at a time from the
//!   storage work list (never-summarised backlog, then new and changed
//!   files as scans find them), sends its extracted text or a small copy of
//!   the picture, and stores the result. Pausable; service problems wait
//!   and retry with back-off instead of marking files failed.
//! - Questions: retrieval runs locally (meaning + words + summaries), only
//!   the best few passages are sent, and the answer's citations are checked
//!   against what was sent.

use crate::{AiAnswer, AiAnswerState, AiConfig, AiSource, AiStatus, AiTest, FileSummary};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use trantor_domain::{
    ChunkId, ErrorKind, FileId, FileRecord, Provenance, RootId, SearchHit, SearchMode,
    SearchRequest, TrantorError, TrantorResult,
};
use trantor_llm::prompt::{self, Evidence};
use trantor_llm::secret::KeyStore;
use trantor_llm::{Client, Endpoint};
use trantor_storage::{Store, SummaryOutcome, SummaryScope};

/// Setting key holding the [`Saved`] endpoint as JSON.
pub const SETTING: &str = "ai.endpoint";
/// Setting key present while summaries are paused.
pub const PAUSED: &str = "ai.paused";

/// Documents summarised from their extracted text: the readable types among
/// Docs, PDFs and Sheets.
pub const DOCUMENT_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "docx", "docm", "pptx", "pptm", "odt", "odp", "pdf", "csv", "tsv",
    "xlsx", "xlsm", "xlsb", "xls", "ods",
];
/// Pictures sent as a small JPEG.
pub const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "jpe", "jfif", "png", "gif", "bmp", "webp"];
/// Larger pictures are skipped.
pub const MAX_IMAGE_BYTES: u64 = 30 * 1024 * 1024;
/// Longest side of the copy sent.
const IMAGE_SIDE: u32 = 1024;
/// Longest summary kept.
const SUMMARY_CHARS: usize = 1_500;
/// Back-off after a service problem.
const FIRST_BACKOFF: Duration = Duration::from_secs(30);
const MAX_BACKOFF: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Saved {
    base_url: String,
    model: String,
    has_key: bool,
}

#[derive(Default)]
struct Inner {
    saved: Option<Saved>,
    client: Option<Arc<Client>>,
    test: AiTest,
    /// Settings that passed the last test (normalised URL and model, key).
    passed: Option<(Endpoint, String)>,
    answer: AiAnswerState,
    working_on: Option<String>,
    problem: Option<String>,
    retry_at: Option<Instant>,
    backoff: Duration,
    picture_refusals: u32,
    picture_ok: bool,
    pictures_skipped: bool,
}

/// Shared state of the AI service.
pub struct Engine {
    keys: Box<dyn KeyStore>,
    inner: Mutex<Inner>,
    paused: AtomicBool,
    test_gen: AtomicU64,
    ask_gen: AtomicU64,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("keys", &self.keys)
            .finish_non_exhaustive()
    }
}

fn endpoint_of(c: &AiConfig) -> Endpoint {
    Endpoint {
        base_url: c.base_url.clone(),
        model: c.model.clone(),
    }
    .normalized()
}

impl Engine {
    /// Load saved settings; the client is built with the key from `keys`.
    pub fn new(store: &Store, keys: Box<dyn KeyStore>) -> Self {
        let saved: Option<Saved> = store
            .setting(SETTING)
            .ok()
            .flatten()
            .and_then(|s| serde_json::from_str(&s).ok());
        let paused = matches!(store.setting(PAUSED), Ok(Some(_)));
        let mut inner = Inner {
            backoff: FIRST_BACKOFF,
            ..Inner::default()
        };
        if let Some(s) = &saved {
            let key = if s.has_key {
                match keys.get() {
                    Ok(Some(k)) => Some(k),
                    Ok(None) => {
                        inner.problem =
                            Some("The API key was not found; enter it again in Settings".into());
                        None
                    }
                    Err(e) => {
                        inner.problem = Some(format!("Could not read the API key: {e}"));
                        None
                    }
                }
            } else {
                None
            };
            if !s.has_key || key.is_some() {
                let ep = Endpoint {
                    base_url: s.base_url.clone(),
                    model: s.model.clone(),
                };
                match Client::new(&ep, key.as_deref()) {
                    Ok(c) => inner.client = Some(Arc::new(c)),
                    Err(e) => inner.problem = Some(e.message),
                }
            }
        }
        inner.saved = saved;
        Self {
            keys,
            inner: Mutex::new(inner),
            paused: AtomicBool::new(paused),
            test_gen: AtomicU64::new(0),
            ask_gen: AtomicU64::new(0),
        }
    }

    fn inner(&self) -> TrantorResult<std::sync::MutexGuard<'_, Inner>> {
        self.inner
            .lock()
            .map_err(|_| TrantorError::internal("AI state poisoned"))
    }

    fn client(&self) -> Option<Arc<Client>> {
        self.inner().ok().and_then(|i| i.client.clone())
    }

    fn scope(&self) -> SummaryScope<'static> {
        let skip = self.inner().map(|i| i.pictures_skipped).unwrap_or(false);
        SummaryScope {
            documents: DOCUMENT_EXTENSIONS,
            images: if skip { &[] } else { IMAGE_EXTENSIONS },
            max_image_bytes: MAX_IMAGE_BYTES,
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }

    pub fn status(&self, store: &Store) -> AiStatus {
        let mut st = AiStatus {
            available: true,
            key_storage: self.keys.describe().to_owned(),
            paused: self.is_paused(),
            ..AiStatus::default()
        };
        let Ok(inner) = self.inner() else {
            return st;
        };
        st.test = inner.test.clone();
        st.answer = inner.answer.clone();
        st.problem = inner.problem.clone();
        st.working_on = inner.working_on.clone();
        st.pictures_skipped = inner.pictures_skipped;
        if let Some(s) = &inner.saved {
            let ep = Endpoint {
                base_url: s.base_url.clone(),
                model: s.model.clone(),
            };
            st.configured = true;
            st.base_url = s.base_url.clone();
            st.model = s.model.clone();
            st.host = ep.host();
            st.where_label = ep.kind().label().to_owned();
            st.has_key = s.has_key;
            drop(inner);
            if let Ok(c) = store.summary_counts(&self.scope()) {
                st.done = c.done;
                st.failed = c.failed;
                st.pending = c.pending;
            }
        }
        st
    }

    /// Start a connection test on its own thread.
    pub fn start_test(self: &Arc<Self>, config: &AiConfig) -> TrantorResult<()> {
        let ep = endpoint_of(config);
        let key = config.api_key.trim().to_owned();
        let client = Client::new(&ep, Some(&key)).map_err(TrantorError::from)?;
        let gen_id = self.test_gen.fetch_add(1, Ordering::AcqRel) + 1;
        {
            let mut i = self.inner()?;
            i.test = AiTest::Running;
            i.passed = None;
        }
        let me = Arc::clone(self);
        std::thread::Builder::new()
            .name("trantor-ai-test".into())
            .spawn(move || {
                let r = client.test();
                if me.test_gen.load(Ordering::Acquire) != gen_id {
                    return; // a newer test started
                }
                if let Ok(mut i) = me.inner() {
                    match r {
                        Ok(reply) => {
                            i.test = AiTest::Passed(if reply.is_empty() {
                                "(empty reply)".into()
                            } else {
                                reply
                            });
                            i.passed = Some((ep, key));
                        }
                        Err(e) => i.test = AiTest::Failed(e.message),
                    }
                }
            })
            .map_err(|e| TrantorError::internal(format!("start test: {e}")))?;
        Ok(())
    }

    /// Save settings that passed the test, store the key and start.
    pub fn save(&self, store: &Store, config: &AiConfig) -> TrantorResult<()> {
        let ep = endpoint_of(config);
        let key = config.api_key.trim().to_owned();
        let mut i = self.inner()?;
        if i.passed.as_ref() != Some(&(ep.clone(), key.clone())) {
            return Err(TrantorError::new(
                ErrorKind::Config,
                "Test these settings successfully before saving",
            ));
        }
        if key.is_empty() {
            self.keys
                .delete()
                .map_err(|e| TrantorError::new(ErrorKind::Config, e))?;
        } else {
            self.keys.set(&key).map_err(|e| {
                TrantorError::new(
                    ErrorKind::Config,
                    format!("Could not store the API key: {e}"),
                )
            })?;
        }
        let saved = Saved {
            base_url: ep.base_url.clone(),
            model: ep.model.clone(),
            has_key: !key.is_empty(),
        };
        let json =
            serde_json::to_string(&saved).map_err(|e| TrantorError::internal(e.to_string()))?;
        store.set_setting(SETTING, Some(&json))?;
        let changed = i.saved.as_ref() != Some(&saved);
        i.client = Some(Arc::new(
            Client::new(&ep, Some(&key)).map_err(TrantorError::from)?,
        ));
        i.saved = Some(saved);
        i.problem = None;
        i.retry_at = None;
        i.backoff = FIRST_BACKOFF;
        i.picture_refusals = 0;
        i.picture_ok = false;
        i.pictures_skipped = false;
        i.test = AiTest::Idle;
        i.passed = None;
        drop(i);
        if changed {
            // A different service or model may manage what failed before.
            store.retry_failed_summaries()?;
        }
        Ok(())
    }

    pub fn remove(&self, store: &Store, forget_summaries: bool) -> TrantorResult<()> {
        self.keys
            .delete()
            .map_err(|e| TrantorError::new(ErrorKind::Config, e))?;
        store.set_setting(SETTING, None)?;
        if forget_summaries {
            store.delete_all_summaries()?;
        }
        let mut i = self.inner()?;
        *i = Inner {
            backoff: FIRST_BACKOFF,
            ..Inner::default()
        };
        Ok(())
    }

    pub fn set_paused(&self, store: &Store, paused: bool) -> TrantorResult<()> {
        store.set_setting(PAUSED, paused.then_some("1"))?;
        self.paused.store(paused, Ordering::Release);
        if !paused && let Ok(mut i) = self.inner() {
            i.retry_at = None;
        }
        Ok(())
    }

    pub fn retry_failures(&self, store: &Store) -> TrantorResult<()> {
        store.retry_failed_summaries()?;
        let mut i = self.inner()?;
        i.retry_at = None;
        i.pictures_skipped = false;
        i.picture_refusals = 0;
        Ok(())
    }

    /// Whether the summary thread has something it could do now.
    pub fn ready_to_summarize(&self) -> bool {
        if self.is_paused() {
            return false;
        }
        self.inner()
            .is_ok_and(|i| i.client.is_some() && i.retry_at.is_none_or(|t| Instant::now() >= t))
    }

    /// Summarise one file. Returns true when a file was handled.
    pub fn summarize_one(&self, store: &Store) -> TrantorResult<bool> {
        if !self.ready_to_summarize() {
            return Ok(false);
        }
        let Some(client) = self.client() else {
            return Ok(false);
        };
        let Some(file) = store
            .pending_summaries(&self.scope(), 1)?
            .into_iter()
            .next()
        else {
            return Ok(false);
        };
        let name = file_name(&file);
        let is_picture = file
            .extension
            .as_deref()
            .is_some_and(|e| IMAGE_EXTENSIONS.contains(&e));
        let messages = if is_picture {
            match small_jpeg(&file.path) {
                Ok(jpeg) => prompt::summarize_image(&name, jpeg),
                Err(e) => {
                    return self.store_outcome(store, &client, &file, SummaryOutcome::Failed(e));
                }
            }
        } else {
            let mut text = String::new();
            for (c, _) in store.file_chunks(file.id)? {
                if text.len() > prompt::DOC_CHARS * 2 {
                    break;
                }
                text.push_str(&c.text);
                text.push('\n');
            }
            if text.trim().is_empty() {
                return self.store_outcome(
                    store,
                    &client,
                    &file,
                    SummaryOutcome::Failed("No readable text to summarise".into()),
                );
            }
            prompt::summarize_text(&name, kind_of(&file), &text)
        };
        if let Ok(mut i) = self.inner() {
            i.working_on = Some(name);
        }
        let result = client.chat(&messages, prompt::SUMMARY_TOKENS);
        if let Ok(mut i) = self.inner() {
            i.working_on = None;
        }
        match result {
            Ok(text) if !text.trim().is_empty() => {
                if let Ok(mut i) = self.inner() {
                    i.problem = None;
                    i.backoff = FIRST_BACKOFF;
                    if is_picture {
                        i.picture_ok = true;
                    }
                }
                let text = prompt::clip(&text, SUMMARY_CHARS);
                self.store_outcome(store, &client, &file, SummaryOutcome::Done(text))
            }
            Ok(_) => self.store_outcome(
                store,
                &client,
                &file,
                SummaryOutcome::Failed("The AI service returned an empty summary".into()),
            ),
            Err(e) if e.is_service_problem() => {
                if let Ok(mut i) = self.inner() {
                    let wait = i.backoff;
                    i.problem = Some(format!(
                        "{}. Trying again in {} min.",
                        e.message,
                        wait.as_secs().div_ceil(60)
                    ));
                    i.retry_at = Some(Instant::now() + wait);
                    i.backoff = (wait * 2).min(MAX_BACKOFF);
                }
                Ok(false)
            }
            Err(e) => {
                let mut detail = e.message;
                if is_picture && let Ok(mut i) = self.inner() {
                    i.picture_refusals += 1;
                    if !i.picture_ok && i.picture_refusals >= 3 {
                        // The model most likely cannot read pictures; stop
                        // sending them this session.
                        i.pictures_skipped = true;
                    }
                    detail = format!("{detail}. The model may not read pictures.");
                }
                self.store_outcome(store, &client, &file, SummaryOutcome::Failed(detail))
            }
        }
    }

    fn store_outcome(
        &self,
        store: &Store,
        client: &Client,
        file: &FileRecord,
        outcome: SummaryOutcome,
    ) -> TrantorResult<bool> {
        let ep = client.endpoint();
        store.save_summary(file, &outcome, &ep.model, &ep.host())?;
        Ok(true)
    }

    pub fn file_summary(&self, store: &Store, file: FileId) -> TrantorResult<Option<FileSummary>> {
        Ok(store.summary(file)?.map(|s| FileSummary {
            text: s.text,
            problem: s.detail,
            model: s.model,
            host: s.host,
            written_at: time::OffsetDateTime::from_unix_timestamp_nanos(
                i128::from(s.created_at_ms) * 1_000_000,
            )
            .ok(),
            current: s.current,
        }))
    }

    pub fn clear_answer(&self) {
        self.ask_gen.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut i) = self.inner() {
            i.answer = AiAnswerState::Idle;
        }
    }

    /// Start answering `question` on its own thread. `search` runs the
    /// app's local search (keyword + meaning).
    pub fn start_ask<S>(
        self: &Arc<Self>,
        store: S,
        question: &str,
        roots: &[RootId],
        search: SearchFn,
    ) -> TrantorResult<()>
    where
        S: std::ops::Deref<Target = Store> + Send + 'static,
    {
        let question = question.trim().to_owned();
        if question.is_empty() {
            return Err(TrantorError::new(
                ErrorKind::InvalidInput,
                "Type a question first",
            ));
        }
        let client = self.client().ok_or_else(|| {
            TrantorError::new(ErrorKind::Config, "Set up an AI service in Settings first")
        })?;
        let gen_id = self.ask_gen.fetch_add(1, Ordering::AcqRel) + 1;
        self.inner()?.answer = AiAnswerState::Working {
            question: question.clone(),
        };
        let me = Arc::clone(self);
        let roots = roots.to_vec();
        std::thread::Builder::new()
            .name("trantor-ai-ask".into())
            .spawn(move || {
                let r = answer(&store, &client, &question, &roots, search.as_ref());
                if me.ask_gen.load(Ordering::Acquire) != gen_id {
                    return;
                }
                if let Ok(mut i) = me.inner() {
                    i.answer = match r {
                        Ok(a) => AiAnswerState::Done(a),
                        Err(e) => AiAnswerState::Failed {
                            question,
                            message: e.message,
                        },
                    };
                }
            })
            .map_err(|e| TrantorError::internal(format!("start question: {e}")))?;
        Ok(())
    }
}

/// The app's local search, handed to the question thread.
pub type SearchFn =
    Arc<dyn Fn(&SearchRequest) -> TrantorResult<Vec<SearchHit>> + Send + Sync + 'static>;

fn file_name(f: &FileRecord) -> String {
    f.path.file_name().map_or_else(
        || f.display_path.clone(),
        |n| n.to_string_lossy().into_owned(),
    )
}

fn kind_of(f: &FileRecord) -> &'static str {
    match f.extension.as_deref() {
        Some("pdf") => "PDF document",
        Some("csv" | "tsv" | "xlsx" | "xlsm" | "xlsb" | "xls" | "ods") => "spreadsheet",
        Some("pptx" | "pptm" | "odp") => "presentation",
        Some("txt" | "md" | "markdown") => "text file",
        _ => "document",
    }
}

/// A JPEG no larger than [`IMAGE_SIDE`] on its longest side.
fn small_jpeg(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let img = image::ImageReader::open(path)
        .and_then(image::ImageReader::with_guessed_format)
        .map_err(|e| format!("Could not open the picture: {e}"))?
        .decode()
        .map_err(|_| "Could not read this picture".to_owned())?;
    let img = if img.width().max(img.height()) > IMAGE_SIDE {
        img.thumbnail(IMAGE_SIDE, IMAGE_SIDE)
    } else {
        img
    };
    let rgb = img.to_rgb8();
    let mut out = std::io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80)
        .encode_image(&rgb)
        .map_err(|e| format!("Could not prepare the picture: {e}"))?;
    Ok(out.into_inner())
}

/// Common words dropped from a question before word matching.
const STOPWORDS: &[&str] = &[
    "a",
    "an",
    "the",
    "and",
    "or",
    "of",
    "to",
    "in",
    "on",
    "at",
    "for",
    "by",
    "with",
    "from",
    "is",
    "are",
    "was",
    "were",
    "be",
    "been",
    "do",
    "does",
    "did",
    "what",
    "which",
    "who",
    "whom",
    "when",
    "where",
    "why",
    "how",
    "i",
    "my",
    "me",
    "we",
    "our",
    "you",
    "your",
    "it",
    "its",
    "this",
    "that",
    "these",
    "those",
    "there",
    "about",
    "any",
    "all",
    "can",
    "could",
    "should",
    "would",
    "will",
    "please",
    "tell",
    "show",
    "find",
    "give",
    "list",
    "explain",
    "file",
    "files",
    "document",
    "documents",
    "say",
    "says",
    "said",
    "have",
    "has",
    "had",
];

fn keywords(question: &str) -> String {
    question
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 1 && !STOPWORDS.contains(&w.to_lowercase().as_str()))
        .collect::<Vec<_>>()
        .join(" ")
}

#[must_use]
pub fn describe(p: &Provenance) -> Option<String> {
    if let Some(n) = p.page {
        Some(format!("page {n}"))
    } else if let Some(n) = p.slide {
        Some(format!("slide {n}"))
    } else {
        p.sheet.as_ref().map(|s| format!("sheet {s}"))
    }
}

struct Candidate {
    file_id: FileId,
    path: std::path::PathBuf,
    name: String,
    chunk: Option<ChunkId>,
    text: Option<(String, Provenance)>,
}

/// Retrieve locally, send the best passages, check citations.
fn answer(
    store: &Store,
    client: &Client,
    question: &str,
    roots: &[RootId],
    search: &(dyn Fn(&SearchRequest) -> TrantorResult<Vec<SearchHit>> + Send + Sync),
) -> TrantorResult<AiAnswer> {
    let host = client.endpoint().host();
    let mut cands: Vec<Candidate> = Vec::new();
    let mut add = |c: Candidate| {
        if cands.len() < prompt::MAX_EVIDENCE && !cands.iter().any(|x| x.file_id == c.file_id) {
            cands.push(c);
        }
    };
    let mut req = SearchRequest::new(question.to_owned());
    req.filters.roots = roots.to_vec();
    req.limit = 12;
    req.mode = SearchMode::Hybrid;
    // 1. Meaning (and all-words) search on the question as typed.
    for h in search(&req)?.into_iter().filter(|h| h.chunk_id.is_some()) {
        add(Candidate {
            file_id: h.file_id,
            path: h.path,
            name: h.file_name,
            chunk: h.chunk_id,
            text: None,
        });
    }
    // 2. Any of the question's significant words in document text.
    let words = keywords(question);
    if !words.is_empty() {
        let mut wreq = req.clone();
        wreq.query = words;
        for m in store.match_chunks_any(&wreq, 12)? {
            add(Candidate {
                file_id: m.file.id,
                path: m.file.path,
                name: m.file_name,
                chunk: Some(m.chunk_id),
                text: Some((m.text, m.provenance)),
            });
        }
        // 3. Summaries (also covers pictures).
        for h in store.search_summaries(&wreq, true, 12)? {
            add(Candidate {
                file_id: h.file_id,
                path: h.path,
                name: h.file_name,
                chunk: None,
                text: None,
            });
        }
    }
    let mut evidence = Vec::new();
    let mut sources = Vec::new();
    for c in cands {
        let text = match (c.text, c.chunk) {
            (Some(t), _) => Some(t),
            (None, Some(id)) => store.chunk_text(id)?,
            (None, None) => None,
        };
        let summary = store
            .summary(c.file_id)?
            .filter(|s| s.current)
            .and_then(|s| s.text);
        if text.is_none() && summary.is_none() {
            continue;
        }
        let location = text.as_ref().and_then(|(_, p)| describe(p));
        let body = text.map(|(t, _)| t).unwrap_or_default();
        let mut sent = String::new();
        if let Some(s) = &summary {
            sent.push_str(&format!("Summary: {}\n", prompt::clip(s, 600)));
        }
        if !body.trim().is_empty() {
            sent.push_str(&prompt::clip(&body, prompt::EXCERPT_CHARS));
        }
        sources.push(AiSource {
            n: sources.len() + 1,
            file_id: c.file_id,
            path: c.path,
            file_name: c.name.clone(),
            location: location.clone(),
            sent_text: sent,
        });
        evidence.push(Evidence {
            file_name: c.name,
            location,
            summary,
            text: body,
        });
    }
    if evidence.is_empty() {
        return Ok(AiAnswer {
            question: question.to_owned(),
            text: "None of your indexed files seem to be about this, so nothing was sent to the \
                   AI service. Try other words, or wait until Trantor has read more files."
                .into(),
            sources,
            cited: Vec::new(),
            invalid_citations: Vec::new(),
            host,
        });
    }
    let text = client
        .chat(&prompt::answer(question, &evidence), prompt::ANSWER_TOKENS)
        .map_err(TrantorError::from)?;
    let (cited, invalid_citations) = prompt::citations(&text, sources.len());
    Ok(AiAnswer {
        question: question.to_owned(),
        text,
        sources,
        cited,
        invalid_citations,
        host,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keywords_drop_question_words() {
        assert_eq!(
            keywords("Why did the pump lose pressure?"),
            "pump lose pressure"
        );
        assert_eq!(keywords("what is it"), "");
    }

    #[test]
    fn document_extensions_are_all_readable() {
        for e in DOCUMENT_EXTENSIONS {
            assert!(trantor_extract::SUPPORTED_EXTENSIONS.contains(e), "{e}");
        }
    }
}
