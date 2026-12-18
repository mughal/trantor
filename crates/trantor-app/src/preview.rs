//! Background previews and optional, paced Windows OCR.
use crate::TextOptions;
use serde::{Deserialize, Serialize};
use std::{ops::Range, time::Duration};
use trantor_domain::{
    FileId, FileRecord, FileState, RootState, TrantorError, TrantorResult,
    ports::{FileRepository, RootRepository},
};
use trantor_storage::Store;

pub const AVAILABLE: bool = cfg!(all(windows, feature = "windows-documents"));
const KEY: &str = "document_preview_v1";
#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub highlights: bool,
    pub auto_pdf: bool,
    pub images: bool,
    pub scans: bool,
    pub paddle: bool,
    pub quiet: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            highlights: true,
            auto_pdf: false,
            images: false,
            scans: false,
            paddle: false,
            quiet: true,
        }
    }
}
impl Preferences {
    #[cfg(all(windows, feature = "windows-documents"))]
    fn recognize(
        self,
        bytes: &[u8],
        #[cfg(feature = "semantic")] paddle: &crate::paddle::Engine,
    ) -> Result<trantor_extract::native::Recognition, String> {
        if self.paddle {
            #[cfg(feature = "semantic")]
            return paddle.recognize(bytes);
            #[cfg(not(feature = "semantic"))]
            return Err("Select Windows OCR in Settings.".into());
        }
        trantor_extract::native::recognize(bytes)
            .map_err(|e| format!("Check Windows OCR language support. {e}"))
    }
    pub(crate) fn load(store: &Store) -> TrantorResult<Self> {
        Ok(store
            .setting(KEY)?
            .and_then(|v| serde_json::from_str(&v).ok())
            .unwrap_or_default())
    }
    pub(crate) fn save(self, store: &Store) -> TrantorResult<()> {
        store.set_setting(
            KEY,
            Some(&serde_json::to_string(&self).map_err(|e| TrantorError::internal(e.to_string()))?),
        )
    }
    #[cfg(any(test, all(windows, feature = "windows-documents")))]
    fn rest(self, elapsed: Duration) -> Duration {
        if self.quiet {
            (elapsed * 3).max(Duration::from_millis(500))
        } else {
            elapsed.max(Duration::from_millis(100))
        }
    }
}

#[derive(Debug)]
pub struct Request {
    pub file: FileId,
    pub query: String,
    pub options: TextOptions,
    /// None requests indexed text only.
    pub page: Option<u32>,
    pub overlay: bool,
}

#[derive(Debug)]
pub struct Passage {
    pub text: String,
    pub ranges: Vec<Range<usize>>,
    pub location: Option<String>,
    pub page: Option<u32>,
}
#[derive(Debug, Default)]
pub struct Output {
    pub passages: Vec<Passage>,
    pub total: usize,
    pub pages: Option<u32>,
    pub image: Option<image::RgbaImage>,
    pub boxes: Vec<[f32; 4]>,
    pub note: Option<String>,
}

fn eligible(store: &Store, file: &FileRecord) -> Result<u64, String> {
    let root = store.root(file.root_id).map_err(|e| e.message)?;
    let p = &root.policy;
    let ext = file.extension.as_deref().unwrap_or("");
    if file.state != FileState::Present
        || matches!(root.state, RootState::Offline | RootState::Inaccessible)
        || (!p.content_extensions.is_empty()
            && !p
                .content_extensions
                .iter()
                .any(|e| e.eq_ignore_ascii_case(ext)))
        || matches!(&file.extractor,trantor_domain::ExtractorStatus::Skipped(s) if s!="metadata only: file type")
    {
        return Err("File unavailable or excluded by folder settings".into());
    }
    Ok(p.max_content_bytes.min(64 * 1024 * 1024))
}

#[cfg(all(windows, feature = "windows-documents"))]
fn unchanged(file: &FileRecord) -> Result<(), String> {
    let metadata = file.path.metadata().map_err(|e| e.to_string())?;
    let modified = metadata.modified().ok().map(time::OffsetDateTime::from);
    if metadata.len() != file.size_bytes || modified != file.modified_at {
        return Err("File changed. Rescan this folder.".into());
    }
    Ok(())
}

#[cfg(all(windows, feature = "windows-documents"))]
fn read(store: &Store, file: &FileRecord) -> Result<Vec<u8>, String> {
    let limit = eligible(store, file)?;
    let root = store.root(file.root_id).map_err(|e| e.message)?;
    let path = file.path.canonicalize().map_err(|e| e.to_string())?;
    if !path.starts_with(root.path.canonicalize().map_err(|e| e.to_string())?) {
        return Err("File is outside its indexed folder".into());
    }
    unchanged(file)?;
    let data = trantor_extract::read_bounded(&path, limit).map_err(|e| e.message)?;
    unchanged(file)?;
    if data.len() as u64 != file.size_bytes {
        return Err("File changed. Rescan this folder.".into());
    }
    Ok(data)
}

pub(crate) fn load(
    store: &Store,
    request: Request,
    #[cfg(all(windows, feature = "windows-documents", feature = "semantic"))]
    paddle: &crate::paddle::Engine,
) -> Result<Output, String> {
    let file = store.file(request.file).map_err(|e| e.message)?;
    eligible(store, &file)?;
    let needle = request.options.key(request.query.trim());
    let mut out = Output::default();
    if let Some(info) = store.content_info(file.id).map_err(|e| e.message)? {
        out.pages = info.meta.pages;
        if matches!(info.extractor.as_str(), "windows-ocr" | "paddle-ocr-en") {
            let label = if info.extractor == "windows-ocr" {
                "Windows OCR"
            } else {
                "PaddleOCR English"
            };
            out.note = Some(if info.warnings.is_empty() {
                label.into()
            } else {
                format!("{label} · {}", info.warnings.join(" "))
            });
        }
    }
    if let Some(page) = request.page {
        #[cfg(all(windows, feature = "windows-documents"))]
        {
            use trantor_extract::native;
            let bytes = read(store, &file)?;
            let data = if file.extension.as_deref() == Some("pdf") {
                let doc = native::pdf(&bytes).map_err(|e| format!("Cannot open PDF. {e}"))?;
                out.pages = doc.PageCount().ok();
                native::render(&doc, page).map_err(|e| format!("Cannot render page {page}. {e}"))?
            } else {
                bytes
            };
            if request.overlay && !needle.is_empty() {
                let prefs = Preferences::load(store).map_err(|e| e.message)?;
                match prefs.recognize(
                    &data,
                    #[cfg(feature = "semantic")]
                    paddle,
                ) {
                    Ok(ocr) => {
                        let ranges = request.options.ranges(&ocr.text, &needle);
                        for (word, rect) in ocr.words {
                            if ranges
                                .iter()
                                .any(|r| r.start < word.end && word.start < r.end)
                            {
                                out.boxes.push(rect);
                            }
                        }
                        out.note = Some(if out.boxes.is_empty() {
                            "OCR could not locate this phrase on the page.".into()
                        } else {
                            if prefs.paddle {
                                "PaddleOCR · approximate line positions"
                            } else {
                                "Windows OCR · approximate word positions"
                            }
                            .into()
                        });
                    }
                    Err(e) => out.note = Some(format!("OCR overlay unavailable. {e}")),
                }
            }
            let mut reader = image::ImageReader::new(std::io::Cursor::new(data))
                .with_guessed_format()
                .map_err(|e| e.to_string())?;
            let mut limits = image::Limits::default();
            limits.max_image_width = Some(5000);
            limits.max_image_height = Some(5000);
            limits.max_alloc = Some(96 * 1024 * 1024);
            reader.limits(limits);
            out.image = Some(
                reader
                    .decode()
                    .map_err(|e| e.to_string())?
                    .thumbnail(1600, 1600)
                    .into_rgba8(),
            );
            return Ok(out);
        }
        #[cfg(not(all(windows, feature = "windows-documents")))]
        return Err(format!("Native preview unavailable for page {page}"));
    }
    if needle.is_empty() {
        return Ok(out);
    }
    for (c, _) in store.file_chunks(file.id).map_err(|e| e.message)? {
        // Bound allocation for very frequent terms in large documents.
        if out.total >= 10_000 {
            out.note = Some("Preview limited to the first 10,000 matches.".into());
            break;
        }
        let mut ranges = request.options.ranges(&c.text, &needle);
        ranges.truncate(10_000 - out.total);
        if ranges.is_empty() {
            continue;
        }
        let p = c.provenance;
        out.total += ranges.len();
        let location = p
            .page
            .map(|n| format!("Page {n}"))
            .or_else(|| p.slide.map(|n| format!("Slide {n}")))
            .or_else(|| p.sheet.map(|s| format!("Sheet {s}")));
        out.passages.push(Passage {
            text: c.text,
            ranges,
            location,
            page: p.page,
        });
    }
    Ok(out)
}

#[cfg(all(windows, feature = "windows-documents"))]
pub(crate) fn index_ocr(
    store: &Store,
    file: &FileRecord,
    prefs: Preferences,
    #[cfg(all(windows, feature = "windows-documents", feature = "semantic"))]
    paddle: &crate::paddle::Engine,
    stop: &dyn Fn() -> bool,
    sleep: impl Fn(Duration),
) -> TrantorResult<u32> {
    use sha2::{Digest, Sha256};
    use trantor_extract::{EXTRACTION_VERSION, Location, Section, chunk::chunk_sections, native};
    use trantor_storage::{ContentMeta, ExtractOutcome, NewExtraction};
    let run = (|| -> Result<Option<NewExtraction>, String> {
        let bytes = read(store, file)?;
        let pdf = if file.extension.as_deref() == Some("pdf") {
            Some(native::pdf(&bytes).map_err(|e| e.to_string())?)
        } else {
            None
        };
        let pages = pdf
            .as_ref()
            .map(|d| d.PageCount())
            .transpose()
            .map_err(|e| e.to_string())?;
        let mut sections = Vec::new();
        let mut warnings = vec![];
        let mut total = 0;
        for n in 1..=pages.unwrap_or(1) {
            if stop() {
                return Ok(None);
            }
            if n > 100 || total >= 4 * 1024 * 1024 {
                warnings.push(format!(
                    "OCR stopped after {} pages at the safety limit.",
                    n - 1
                ));
                break;
            }
            let started = std::time::Instant::now();
            let rendered;
            let page = if let Some(doc) = &pdf {
                rendered = native::render(doc, n).map_err(|e| e.to_string())?;
                &rendered
            } else {
                &bytes
            };
            if stop() {
                return Ok(None);
            }
            let result = prefs.recognize(
                page,
                #[cfg(feature = "semantic")]
                paddle,
            );
            if stop() {
                return Ok(None);
            }
            sleep(prefs.rest(started.elapsed()));
            if stop() {
                return Ok(None);
            }
            let text = result?.text;
            total += text.len();
            sections.push(Section {
                text,
                location: Location {
                    page: pages.map(|_| n),
                    ..Default::default()
                },
            });
        }
        if total == 0 {
            warnings.push("No text recognized.".into());
        }
        let words = sections
            .iter()
            .map(|s| s.text.split_whitespace().count() as u64)
            .sum();
        unchanged(file)?;
        let chunks = chunk_sections(&sections, EXTRACTION_VERSION);
        Ok(Some(NewExtraction {
            content_hash: Sha256::digest(&bytes).into(),
            extractor: if prefs.paddle {
                "paddle-ocr-en"
            } else {
                "windows-ocr"
            }
            .into(),
            extractor_version: 1,
            chunker_version: EXTRACTION_VERSION,
            warnings,
            meta: ContentMeta {
                pages,
                words,
                ..Default::default()
            },
            chunks,
        }))
    })();
    if stop() {
        return Ok(0);
    }
    match run {
        Ok(None) => return Ok(0),
        Ok(Some(x)) => {
            store.save_extraction(file, &x)?;
        }
        Err(e) => {
            let reason = format!("OCR failed: {e}");
            store.mark_extraction(file, ExtractOutcome::Failed, &reason)?;
            return Err(TrantorError::internal(reason));
        }
    }
    Ok(1)
}

#[cfg(not(all(windows, feature = "windows-documents")))]
pub(crate) fn index_ocr(
    _: &Store,
    _: &FileRecord,
    _: Preferences,
    _: &dyn Fn() -> bool,
    _: impl Fn(Duration),
) -> TrantorResult<u32> {
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quiet_ocr_rests_longer_than_work() {
        let cost = Duration::from_millis(400);
        let quiet = Preferences::default();
        assert_eq!(quiet.rest(cost), cost * 3);
        assert_eq!(
            Preferences {
                quiet: false,
                ..quiet
            }
            .rest(cost),
            cost
        );
    }
}
