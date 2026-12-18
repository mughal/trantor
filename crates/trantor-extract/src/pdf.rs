//! PDF text per page via `lopdf`. Scripts, forms and attachments are
//! ignored; only page content streams are decoded. Scanned PDFs (images
//! only) yield a warning and may be queued separately for opt-in OCR.

use crate::{DocSummary, Limits, Location, Parsed, Section};
use lopdf::{Document, Object};
use trantor_domain::{CancelToken, ErrorKind, TrantorError, TrantorResult};

pub(crate) fn parse(bytes: &[u8], limits: &Limits, cancel: &CancelToken) -> TrantorResult<Parsed> {
    let doc = Document::load_mem(bytes).map_err(|e| {
        let m = e.to_string();
        if m.to_lowercase().contains("decrypt") || m.to_lowercase().contains("password") {
            TrantorError::new(ErrorKind::Encrypted, "password-protected PDF")
        } else {
            TrantorError::new(ErrorKind::InvalidInput, format!("not a readable PDF: {m}"))
        }
    })?;
    if doc.is_encrypted() {
        return Err(TrantorError::new(
            ErrorKind::Encrypted,
            "password-protected PDF",
        ));
    }
    let pages = doc.get_pages();
    let mut summary = DocSummary {
        pages: u32::try_from(pages.len()).ok(),
        title: title(&doc),
        ..DocSummary::default()
    };
    let mut sections = Vec::new();
    let mut warnings = Vec::new();
    let mut failed = 0u32;
    for &n in pages.keys() {
        if n > limits.max_pdf_pages {
            warnings.push(format!(
                "text read from the first {} pages only",
                limits.max_pdf_pages
            ));
            break;
        }
        cancel.check()?;
        match doc.extract_text(&[n]) {
            Ok(t) => sections.push(Section {
                location: Location {
                    page: Some(n),
                    ..Location::default()
                },
                text: t.replace("\r\n", "\n"),
            }),
            Err(_) => failed += 1,
        }
    }
    if failed > 0 {
        warnings.push(format!("{failed} page(s) could not be decoded"));
    }
    if sections.iter().all(|s| s.text.trim().is_empty()) && !pages.is_empty() {
        warnings.push("no text layer found (scanned PDF?)".into());
    }
    summary.sheets.clear();
    Ok(Parsed {
        sections,
        summary,
        warnings,
    })
}

fn title(doc: &Document) -> Option<String> {
    let info = doc.trailer.get(b"Info").ok()?;
    let dict = match info {
        Object::Reference(id) => doc.get_object(*id).ok()?.as_dict().ok()?,
        Object::Dictionary(d) => d,
        _ => return None,
    };
    let raw = dict.get(b"Title").ok()?;
    let t = lopdf::decode_text_string(raw).ok()?;
    let t = t.trim().to_owned();
    (!t.is_empty()).then_some(t)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use lopdf::content::{Content, Operation};
    use lopdf::{Stream, dictionary};

    /// A minimal PDF with one line of Helvetica text per page.
    pub(crate) fn pdf_bytes(pages: &[&str]) -> Vec<u8> {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font_id = doc.add_object(dictionary! {
            "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        });
        let resources_id = doc.add_object(dictionary! {
            "Font" => dictionary! { "F1" => font_id },
        });
        let mut kids = Vec::new();
        for text in pages {
            let content = Content {
                operations: vec![
                    Operation::new("BT", vec![]),
                    Operation::new("Tf", vec!["F1".into(), 24.into()]),
                    Operation::new("Td", vec![100.into(), 600.into()]),
                    Operation::new("Tj", vec![Object::string_literal(*text)]),
                    Operation::new("ET", vec![]),
                ],
            };
            let content_id = doc.add_object(Stream::new(
                dictionary! {},
                content.encode().expect("encode"),
            ));
            let page_id = doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id, "Contents" => content_id,
            });
            kids.push(page_id.into());
        }
        let count = i64::try_from(kids.len()).expect("count");
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => kids, "Count" => count,
                "Resources" => resources_id, "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            }),
        );
        let catalog_id = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog_id);
        let mut out = Vec::new();
        doc.save_to(&mut out).expect("save");
        out
    }

    #[test]
    fn text_per_page() {
        let bytes = pdf_bytes(&["Quarterly pump report", "Second page findings"]);
        let p = parse(&bytes, &Limits::default(), &CancelToken::new()).expect("pdf");
        assert_eq!(p.summary.pages, Some(2));
        assert_eq!(p.sections.len(), 2);
        assert!(
            p.sections[0].text.contains("Quarterly pump report"),
            "{:?}",
            p.sections[0].text
        );
        assert_eq!(p.sections[1].location.page, Some(2));
    }

    #[test]
    fn garbage_is_invalid_input() {
        let err =
            parse(b"%PDF-1.4 garbage", &Limits::default(), &CancelToken::new()).expect_err("bad");
        assert!(matches!(err.kind, ErrorKind::InvalidInput), "{err}");
    }
    #[cfg(all(windows, feature = "windows-documents"))]
    #[test]
    fn windows_pdf_roundtrip() {
        use crate::native::*;
        assert!(pdf(b"not a PDF").is_err());
        let doc = pdf(&pdf_bytes(&["Budget report", "Invoice number"])).expect("load");
        assert_eq!(doc.PageCount().expect("count"), 2);
        assert!(render(&doc, 3).is_err());
        let page = render(&doc, 2).expect("render");
        assert!(page.starts_with(b"\x89PNG"));
        let recognized = recognize(&page);
        if std::env::var_os("TRANTOR_TEST_WINDOWS_OCR").is_some() {
            eprintln!(
                "Windows recognition: {:?}",
                recognized.as_ref().map(|r| &r.text)
            );
            assert!(recognized.is_ok());
        }
        if let Ok(text) = recognized {
            assert!(
                text.text.to_lowercase().contains("invoice"),
                "{}",
                text.text
            );
            assert!(!text.words.is_empty());
        }
    }
}
