//! Quick facts about one file for the desktop preview pane: page count of a
//! PDF or Word document, sheets of a workbook, slides of a presentation,
//! pixel size of an image.
//!
//! Reads only container metadata (document properties, the workbook's sheet
//! list, the PDF page tree, an image header); no document text is
//! extracted, stored or sent anywhere. Bounded by [`MAX_BYTES`]. Never opens
//! cloud-only placeholders, because reading them triggers a download
//! (ADR-0007 §5). Call it off the UI thread.

use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Files larger than this are not opened for facts.
pub const MAX_BYTES: u64 = 256 * 1024 * 1024;
/// Largest zip member (document properties, workbook) read into memory.
const MAX_XML_BYTES: u64 = 8 * 1024 * 1024;

/// One labelled fact, e.g. ("Pages", "12").
pub type Fact = (String, String);

/// What could be learned about a file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileFacts {
    pub facts: Vec<Fact>,
    /// Sheet names of a workbook, in order.
    pub sheets: Vec<String>,
    /// Why nothing (or not everything) could be read.
    pub note: Option<String>,
}

impl FileFacts {
    fn note(text: impl Into<String>) -> Self {
        Self {
            note: Some(text.into()),
            ..Self::default()
        }
    }

    fn push(&mut self, label: &str, value: impl ToString) {
        self.facts.push((label.to_owned(), value.to_string()));
    }
}

/// Gather facts for `path`. Never fails: problems become [`FileFacts::note`].
#[must_use]
pub fn file_facts(path: &Path) -> FileFacts {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => return FileFacts::note(format!("Could not read the file: {e}")),
    };
    if is_cloud_only(&meta) {
        return FileFacts::note("Cloud-only file: not opened, to avoid downloading it");
    }
    if meta.len() > MAX_BYTES {
        return FileFacts::note("Large file: details not read");
    }
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let result = match ext.as_str() {
        "pdf" => pdf(path),
        "docx" | "docm" | "dotx" => office(path, &[("Pages", "Pages"), ("Words", "Words")]),
        "pptx" | "pptm" | "ppsx" => office(path, &[("Slides", "Slides")]),
        "xlsx" | "xlsm" | "xltx" => workbook(path),
        "jpg" | "jpeg" | "jpe" | "jfif" | "png" | "gif" | "bmp" | "webp" => image_size(path),
        "doc" | "xls" | "ppt" => Ok(FileFacts::note(
            "Older Office format: details not available yet",
        )),
        _ => Ok(FileFacts::default()),
    };
    result.unwrap_or_else(FileFacts::note)
}

#[cfg(windows)]
fn is_cloud_only(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    trantor_fs::platform::flags_from_attributes(meta.file_attributes()).cloud_only
}

#[cfg(not(windows))]
fn is_cloud_only(_meta: &std::fs::Metadata) -> bool {
    false
}

fn pdf(path: &Path) -> Result<FileFacts, String> {
    let doc = lopdf::Document::load(path).map_err(|e| match e {
        lopdf::Error::Decryption(_) => "Password-protected PDF".to_owned(),
        other => format!("Could not read this PDF ({other})"),
    })?;
    let mut f = FileFacts::default();
    f.push("Pages", doc.get_pages().len());
    if doc.is_encrypted() {
        f.push("Protection", "encrypted");
    }
    Ok(f)
}

fn open_zip(path: &Path) -> Result<zip::ZipArchive<File>, String> {
    let file = File::open(path).map_err(|e| format!("Could not open the file: {e}"))?;
    zip::ZipArchive::new(file)
        .map_err(|_| "Could not read this document (damaged, or password-protected)".to_owned())
}

fn read_member(archive: &mut zip::ZipArchive<File>, name: &str) -> Option<String> {
    let entry = archive.by_name(name).ok()?;
    if entry.size() > MAX_XML_BYTES {
        return None;
    }
    let mut text = String::new();
    entry.take(MAX_XML_BYTES).read_to_string(&mut text).ok()?;
    Some(text)
}

/// Text of the first `<tag>…</tag>` element (no nesting needed here).
fn element<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find("</")? + start;
    Some(xml[start..end].trim())
}

/// Counts that Office stores in `docProps/app.xml` when the file is saved.
fn office(path: &Path, wanted: &[(&str, &str)]) -> Result<FileFacts, String> {
    let mut archive = open_zip(path)?;
    let mut f = FileFacts::default();
    let Some(app) = read_member(&mut archive, "docProps/app.xml") else {
        return Ok(FileFacts::note(
            "This document does not record its page count",
        ));
    };
    for (tag, label) in wanted {
        if let Some(v) = element(&app, tag).and_then(|v| v.parse::<u64>().ok()) {
            f.push(label, v);
        }
    }
    if f.facts.is_empty() {
        f.note = Some("This document does not record its page count".into());
    }
    Ok(f)
}

/// Sheet names from `xl/workbook.xml`.
fn workbook(path: &Path) -> Result<FileFacts, String> {
    let mut archive = open_zip(path)?;
    let xml = read_member(&mut archive, "xl/workbook.xml")
        .ok_or_else(|| "Could not read the workbook's sheet list".to_owned())?;
    let sheets = sheet_names(&xml);
    let mut f = FileFacts::default();
    f.push("Sheets", sheets.len());
    f.sheets = sheets;
    Ok(f)
}

fn sheet_names(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<sheet ") {
        rest = &rest[i + 7..];
        let tag_end = rest.find('>').unwrap_or(rest.len());
        let tag = &rest[..tag_end];
        if let Some(n) = tag.find("name=\"") {
            let v = &tag[n + 6..];
            if let Some(q) = v.find('"') {
                out.push(unescape(&v[..q]));
            }
        }
    }
    out
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn image_size(path: &Path) -> Result<FileFacts, String> {
    let (w, h) =
        image::image_dimensions(path).map_err(|_| "Could not read the image size".to_owned())?;
    let mut f = FileFacts::default();
    f.push("Dimensions", format!("{w} × {h} pixels"));
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_with(path: &Path, members: &[(&str, &str)]) {
        let file = File::create(path).expect("create");
        let mut z = zip::ZipWriter::new(file);
        for (name, body) in members {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .expect("start");
            z.write_all(body.as_bytes()).expect("write");
        }
        z.finish().expect("finish");
    }

    #[test]
    fn word_pages_and_words_from_properties() {
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("report.docx");
        zip_with(
            &p,
            &[(
                "docProps/app.xml",
                "<Properties><Pages>7</Pages><Words>1234</Words></Properties>",
            )],
        );
        let f = file_facts(&p);
        assert_eq!(
            f.facts,
            vec![
                ("Pages".to_owned(), "7".to_owned()),
                ("Words".to_owned(), "1234".to_owned())
            ]
        );
    }

    #[test]
    fn workbook_sheets_in_order() {
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("budget.xlsx");
        zip_with(
            &p,
            &[(
                "xl/workbook.xml",
                r#"<workbook><sheets><sheet name="Summary" sheetId="1"/><sheet name="Q1 &amp; Q2" sheetId="2"/></sheets></workbook>"#,
            )],
        );
        let f = file_facts(&p);
        assert_eq!(f.facts[0], ("Sheets".to_owned(), "2".to_owned()));
        assert_eq!(f.sheets, ["Summary", "Q1 & Q2"]);
    }

    #[test]
    fn pdf_page_count() {
        use lopdf::{Document, Object, Stream, dictionary};
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let content = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
        let kids: Vec<Object> = (0..3)
            .map(|_| {
                doc.add_object(dictionary! {
                    "Type" => "Page", "Parent" => pages_id, "Contents" => content,
                })
                .into()
            })
            .collect();
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! {
                "Type" => "Pages", "Kids" => kids, "Count" => 3,
                "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("three.pdf");
        doc.save(&p).expect("save");
        assert_eq!(
            file_facts(&p).facts[0],
            ("Pages".to_owned(), "3".to_owned())
        );
    }

    #[test]
    fn image_dimensions_from_header() {
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("pic.png");
        image::RgbImage::new(64, 32).save(&p).expect("save png");
        assert_eq!(
            file_facts(&p).facts[0],
            ("Dimensions".to_owned(), "64 × 32 pixels".to_owned())
        );
    }

    #[test]
    fn broken_and_missing_files_give_notes_not_errors() {
        let d = tempfile::tempdir().expect("tmp");
        let p = d.path().join("broken.xlsx");
        std::fs::write(&p, b"not a zip").expect("write");
        assert!(file_facts(&p).note.is_some());
        let p = d.path().join("broken.pdf");
        std::fs::write(&p, b"%PDF-1.4 garbage").expect("write");
        assert!(file_facts(&p).note.is_some());
        assert!(file_facts(&d.path().join("gone.docx")).note.is_some());
        assert_eq!(
            file_facts(&d.path().join("x.zip"))
                .note
                .as_deref()
                .map(|_| ()),
            Some(())
        );
    }
}
