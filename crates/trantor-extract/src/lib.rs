//! Content extraction for Trantor: plain text, Markdown, CSV, HTML, e-mail
//! (`.eml`), Word (`.docx`, `.odt`), PowerPoint (`.pptx`, `.odp`), Excel and
//! other spreadsheets (`.xlsx`, `.xlsm`, `.xls`, `.ods`) and PDF.
//!
//! Every extractor works on an in-memory copy of the file (read once, bounded
//! by the root's `max_content_bytes`), so the SHA-256 content hash and the
//! extracted text always describe the same bytes. Text is split into
//! deterministic chunks with provenance (page, slide or sheet) by [`chunk`].
//!
//! Safety rules (AGENTS.md, SPEC §11):
//! - nothing embedded is ever executed: macros, scripts and OLE objects are
//!   ignored, only text nodes are read;
//! - ZIP containers are bounded per entry and in total (zip bombs);
//! - extracted text is capped at [`Limits::max_text_bytes`] with a warning;
//! - a parser panic on a malformed file becomes an `InvalidInput` error for
//!   that file only.
//!
//! Legacy binary Word/PowerPoint (`.doc`, `.ppt`), RTF and Outlook `.msg`
//! are reported as [`Format::Unsupported`] for now.

pub mod chunk;
mod html;
#[cfg(all(windows, feature = "windows-documents"))]
pub mod native;
mod ooxml;
mod pdf;
mod sheet;
mod text;

use sha2::{Digest, Sha256};
use std::io::Read;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use trantor_domain::ports::{ContentExtractor, CrateStatus, ExtractedDocument};
use trantor_domain::{CancelToken, ErrorKind, FileRecord, TrantorError, TrantorResult};

/// Implementation status reported by `trantor doctor`.
pub const STATUS: CrateStatus = CrateStatus {
    name: env!("CARGO_PKG_NAME"),
    phase: 2,
    implemented: true,
};

/// Version of the extractors plus chunker. Bump when output changes so stored
/// content is re-extracted (it keys `extraction_runs` and embeddings).
pub const EXTRACTION_VERSION: u32 = 1;

/// Resource limits for one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Files larger than this are not read.
    pub max_file_bytes: u64,
    /// Extracted text beyond this is dropped with a warning.
    pub max_text_bytes: usize,
    /// Largest uncompressed ZIP entry that is read.
    pub max_zip_entry_bytes: u64,
    /// Total uncompressed bytes read from one ZIP container.
    pub max_zip_total_bytes: u64,
    /// Spreadsheet cells read per workbook.
    pub max_cells: usize,
    /// PDF pages whose text is extracted.
    pub max_pdf_pages: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_file_bytes: 64 * 1024 * 1024,
            max_text_bytes: 8 * 1024 * 1024,
            max_zip_entry_bytes: 128 * 1024 * 1024,
            max_zip_total_bytes: 512 * 1024 * 1024,
            max_cells: 2_000_000,
            max_pdf_pages: 5_000,
        }
    }
}

/// Which extractor handles a file, chosen by extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    PlainText,
    Html,
    Docx,
    Pptx,
    OpenDocText,
    OpenDocPresentation,
    Spreadsheet,
    Pdf,
    /// A document type we know but cannot read yet.
    Unsupported,
}

impl Format {
    /// Format for a lowercase extension without the dot; `None` if the
    /// extension is not a document type at all (images, binaries...).
    #[must_use]
    pub fn from_extension(ext: &str) -> Option<Self> {
        Some(match ext {
            "txt" | "md" | "markdown" | "csv" | "tsv" | "log" | "eml" | "json" | "xml" => {
                Self::PlainText
            }
            "html" | "htm" => Self::Html,
            "docx" | "docm" => Self::Docx,
            "pptx" | "pptm" => Self::Pptx,
            "odt" => Self::OpenDocText,
            "odp" => Self::OpenDocPresentation,
            "xlsx" | "xlsm" | "xlsb" | "xls" | "ods" => Self::Spreadsheet,
            "pdf" => Self::Pdf,
            "doc" | "ppt" | "rtf" | "msg" => Self::Unsupported,
            _ => return None,
        })
    }

    /// Extractor name stored with the extraction run.
    #[must_use]
    pub const fn extractor_name(self) -> &'static str {
        match self {
            Self::PlainText => "text",
            Self::Html => "html",
            Self::Docx => "docx",
            Self::Pptx => "pptx",
            Self::OpenDocText => "odt",
            Self::OpenDocPresentation => "odp",
            Self::Spreadsheet => "spreadsheet",
            Self::Pdf => "pdf",
            Self::Unsupported => "unsupported",
        }
    }
}

/// Extensions with a working extractor (for queue queries).
pub const SUPPORTED_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "csv", "tsv", "log", "eml", "json", "xml", "html", "htm", "docx",
    "docm", "pptx", "pptm", "odt", "odp", "xlsx", "xlsm", "xlsb", "xls", "ods", "pdf",
];

/// Extensions that are documents but have no extractor yet.
pub const UNSUPPORTED_DOCUMENT_EXTENSIONS: &[&str] = &["doc", "ppt", "rtf", "msg"];

/// Where a run of text sits in the source document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Location {
    pub page: Option<u32>,
    pub slide: Option<u32>,
    pub sheet: Option<String>,
}

/// One logical part of a document (a page, slide, sheet or the whole body).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Section {
    pub location: Location,
    pub text: String,
}

/// Cheap structural facts found while extracting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocSummary {
    pub pages: Option<u32>,
    pub slides: Option<u32>,
    pub sheets: Vec<String>,
    pub words: u64,
    pub title: Option<String>,
}

/// Result of extracting one file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extraction {
    pub format: Format,
    /// SHA-256 of the bytes that were parsed.
    pub content_hash: [u8; 32],
    pub summary: DocSummary,
    pub document: ExtractedDocument,
}

/// What an individual parser returns before chunking.
#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub sections: Vec<Section>,
    pub summary: DocSummary,
    pub warnings: Vec<String>,
}

/// Read `path` and extract its text. `ext` is the lowercase extension.
///
/// Errors: `Unsupported` for unknown or not-yet-supported formats,
/// `Encrypted` for password-protected files, `LimitExceeded` for files over
/// the size limit, `InvalidInput` for malformed files, `Cancelled`, and I/O
/// kinds (`NotFound`, `AccessDenied`, `Busy`) from reading.
pub fn extract_path(
    path: &Path,
    ext: &str,
    limits: &Limits,
    cancel: &CancelToken,
) -> TrantorResult<Extraction> {
    let format = Format::from_extension(ext)
        .filter(|f| *f != Format::Unsupported)
        .ok_or_else(|| TrantorError::unsupported(format!("no extractor for .{ext} files")))?;
    let bytes = read_bounded(path, limits.max_file_bytes)?;
    cancel.check()?;
    extract_bytes(&bytes, format, limits, cancel)
}

/// Extract from bytes already in memory.
pub fn extract_bytes(
    bytes: &[u8],
    format: Format,
    limits: &Limits,
    cancel: &CancelToken,
) -> TrantorResult<Extraction> {
    let content_hash: [u8; 32] = Sha256::digest(bytes).into();
    let parsed = catch_unwind(AssertUnwindSafe(|| parse(bytes, format, limits, cancel))).map_err(
        |_| {
            TrantorError::new(
                ErrorKind::InvalidInput,
                format!(
                    "{} parser failed on a malformed file",
                    format.extractor_name()
                ),
            )
        },
    )??;
    cancel.check()?;
    let Parsed {
        mut sections,
        mut summary,
        mut warnings,
    } = parsed;
    cap_text(&mut sections, limits.max_text_bytes, &mut warnings);
    summary.words = sections
        .iter()
        .map(|s| s.text.split_whitespace().count() as u64)
        .sum();
    let chunks = chunk::chunk_sections(&sections, EXTRACTION_VERSION);
    Ok(Extraction {
        format,
        content_hash,
        summary,
        document: ExtractedDocument {
            extractor: format.extractor_name().to_owned(),
            extractor_version: EXTRACTION_VERSION,
            chunks,
            warnings,
        },
    })
}

fn parse(
    bytes: &[u8],
    format: Format,
    limits: &Limits,
    cancel: &CancelToken,
) -> TrantorResult<Parsed> {
    match format {
        Format::PlainText => Ok(text::parse(bytes)),
        Format::Html => Ok(html::parse(bytes)),
        Format::Docx => ooxml::docx(bytes, limits, cancel),
        Format::Pptx => ooxml::pptx(bytes, limits, cancel),
        Format::OpenDocText => ooxml::odf(bytes, limits, false),
        Format::OpenDocPresentation => ooxml::odf(bytes, limits, true),
        Format::Spreadsheet => sheet::parse(bytes, limits, cancel),
        Format::Pdf => pdf::parse(bytes, limits, cancel),
        Format::Unsupported => Err(TrantorError::unsupported("format not supported yet")),
    }
}

pub fn read_bounded(path: &Path, max: u64) -> TrantorResult<Vec<u8>> {
    let file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    if len > max {
        return Err(TrantorError::new(
            ErrorKind::LimitExceeded,
            format!("file is {len} bytes, over the {max} byte content limit"),
        ));
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    file.take(max + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(TrantorError::new(
            ErrorKind::LimitExceeded,
            "file grew past the content limit while reading",
        ));
    }
    Ok(bytes)
}

fn cap_text(sections: &mut Vec<Section>, max: usize, warnings: &mut Vec<String>) {
    let mut used = 0usize;
    let mut keep = sections.len();
    for (i, s) in sections.iter_mut().enumerate() {
        if used + s.text.len() > max {
            let room = max.saturating_sub(used);
            let mut cut = room.min(s.text.len());
            while !s.text.is_char_boundary(cut) {
                cut -= 1;
            }
            s.text.truncate(cut);
            keep = i + 1;
            warnings.push(format!("text truncated at {max} bytes"));
            break;
        }
        used += s.text.len();
    }
    sections.truncate(keep);
    sections.retain(|s| !s.text.trim().is_empty());
}

/// [`ContentExtractor`] over [`extract_path`] with fixed limits.
#[derive(Debug, Clone, Default)]
pub struct Extractor {
    pub limits: Limits,
}

impl ContentExtractor for Extractor {
    fn name(&self) -> &str {
        "trantor-extract"
    }

    fn supports(&self, file: &FileRecord) -> bool {
        file.extension
            .as_deref()
            .and_then(Format::from_extension)
            .is_some_and(|f| f != Format::Unsupported)
    }

    fn extract(&self, file: &FileRecord, cancel: &CancelToken) -> TrantorResult<ExtractedDocument> {
        let ext = file.extension.as_deref().unwrap_or_default();
        extract_path(&file.path, ext, &self.limits, cancel).map(|e| e.document)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_implemented() {
        const { assert!(STATUS.implemented) };
    }

    #[test]
    fn formats_by_extension() {
        assert_eq!(Format::from_extension("docx"), Some(Format::Docx));
        assert_eq!(Format::from_extension("xls"), Some(Format::Spreadsheet));
        assert_eq!(Format::from_extension("doc"), Some(Format::Unsupported));
        assert_eq!(Format::from_extension("jpg"), None);
        for e in SUPPORTED_EXTENSIONS {
            assert!(
                matches!(Format::from_extension(e), Some(f) if f != Format::Unsupported),
                "{e}"
            );
        }
        for e in UNSUPPORTED_DOCUMENT_EXTENSIONS {
            assert_eq!(Format::from_extension(e), Some(Format::Unsupported), "{e}");
        }
    }

    #[test]
    fn text_cap_truncates_on_char_boundary() {
        let mut s = vec![Section {
            text: "héllo wörld".into(),
            ..Section::default()
        }];
        let mut w = Vec::new();
        cap_text(&mut s, 2, &mut w);
        assert_eq!(s[0].text, "h");
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn oversized_file_is_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let p = dir.path().join("a.txt");
        std::fs::write(&p, "0123456789").expect("write");
        let limits = Limits {
            max_file_bytes: 5,
            ..Limits::default()
        };
        let err = extract_path(&p, "txt", &limits, &CancelToken::new()).expect_err("too big");
        assert_eq!(err.kind, ErrorKind::LimitExceeded);
    }

    #[test]
    fn unsupported_format_is_reported() {
        let err = extract_path(
            Path::new("x.doc"),
            "doc",
            &Limits::default(),
            &CancelToken::new(),
        )
        .expect_err("doc");
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }
}
