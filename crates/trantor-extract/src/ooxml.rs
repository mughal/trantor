//! ZIP + XML documents: Word (`.docx`), PowerPoint (`.pptx`) and
//! OpenDocument text/presentation (`.odt`, `.odp`).
//!
//! Only XML text nodes are read. Macros (`vbaProject.bin`), embedded
//! objects and external relationships are never opened.

use crate::{DocSummary, Limits, Location, Parsed, Section};
use quick_xml::Reader;
use quick_xml::events::Event;
use std::io::{Cursor, Read};
use trantor_domain::{CancelToken, ErrorKind, TrantorError, TrantorResult};
use zip::ZipArchive;
use zip::result::ZipError;

type Zip<'a> = ZipArchive<Cursor<&'a [u8]>>;

struct Container<'a> {
    zip: Zip<'a>,
    read_total: u64,
    limits: Limits,
}

impl<'a> Container<'a> {
    fn open(bytes: &'a [u8], limits: &Limits) -> TrantorResult<Self> {
        let zip = ZipArchive::new(Cursor::new(bytes)).map_err(|e| match e {
            // OOXML files with a password are OLE containers, not ZIPs.
            ZipError::InvalidArchive(_) if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) => {
                TrantorError::new(ErrorKind::Encrypted, "password-protected document")
            }
            e => TrantorError::new(
                ErrorKind::InvalidInput,
                format!("not a valid document: {e}"),
            ),
        })?;
        Ok(Self {
            zip,
            read_total: 0,
            limits: *limits,
        })
    }

    fn names(&self) -> Vec<String> {
        self.zip
            .file_names()
            .filter_map(Result::ok)
            .map(|n| n.into_owned())
            .collect()
    }

    /// Read one entry as UTF-8 text; `None` if it does not exist.
    fn read(&mut self, name: &str) -> TrantorResult<Option<String>> {
        let mut entry = match self.zip.by_name(name) {
            Ok(e) => e,
            Err(ZipError::FileNotFound) => return Ok(None),
            Err(ZipError::UnsupportedArchive(m)) if m.contains("assword") => {
                return Err(TrantorError::new(
                    ErrorKind::Encrypted,
                    "encrypted document",
                ));
            }
            Err(e) => {
                return Err(TrantorError::new(
                    ErrorKind::InvalidInput,
                    format!("{name}: {e}"),
                ));
            }
        };
        let cap = self.limits.max_zip_entry_bytes.min(
            self.limits
                .max_zip_total_bytes
                .saturating_sub(self.read_total),
        );
        if entry.size() > cap {
            return Err(TrantorError::new(
                ErrorKind::LimitExceeded,
                format!("{name} expands past the size limit"),
            ));
        }
        let mut buf = Vec::new();
        (&mut entry)
            .take(cap + 1)
            .read_to_end(&mut buf)
            .map_err(|e| TrantorError::new(ErrorKind::InvalidInput, format!("{name}: {e}")))?;
        if buf.len() as u64 > cap {
            return Err(TrantorError::new(
                ErrorKind::LimitExceeded,
                format!("{name} expands past the size limit"),
            ));
        }
        self.read_total += buf.len() as u64;
        Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
    }
}

/// Collect text from XML. `text_tags` hold text; `para_tags` end a line;
/// `tab_tags`/`break_tags` insert whitespace. Tag names are matched on the
/// local name (without namespace prefix).
struct TextRules<'r> {
    text_tags: &'r [&'r str],
    para_tags: &'r [&'r str],
    space_tags: &'r [&'r str],
    /// When true, any text node counts (OpenDocument), not just `text_tags`.
    all_text: bool,
}

const WORD: TextRules<'static> = TextRules {
    text_tags: &["t"],
    para_tags: &["p", "tr"],
    space_tags: &["tab", "br", "cr", "tc"],
    all_text: false,
};

const DRAWING: TextRules<'static> = TextRules {
    text_tags: &["t"],
    para_tags: &["p"],
    space_tags: &["br", "tab"],
    all_text: false,
};

const ODF: TextRules<'static> = TextRules {
    text_tags: &[],
    para_tags: &["p", "h", "page"],
    space_tags: &["tab", "s", "line-break", "table-cell"],
    all_text: true,
};

fn xml_text(xml: &str, rules: &TextRules<'_>) -> TrantorResult<String> {
    let mut reader = Reader::from_str(xml);
    let mut out = String::new();
    let mut depth_in_text = 0usize;
    loop {
        let ev = reader
            .read_event()
            .map_err(|e| TrantorError::new(ErrorKind::InvalidInput, format!("bad XML: {e}")))?;
        match ev {
            Event::Start(e) => {
                let n = e.local_name();
                if rules.text_tags.contains(&n.as_ref()) {
                    depth_in_text += 1;
                } else if rules.space_tags.contains(&n.as_ref()) {
                    out.push(' ');
                }
            }
            Event::Empty(e) => {
                let n = e.local_name();
                if rules.space_tags.contains(&n.as_ref()) {
                    out.push(' ');
                } else if rules.para_tags.contains(&n.as_ref()) {
                    out.push('\n');
                }
            }
            Event::End(e) => {
                let n = e.local_name();
                if rules.text_tags.contains(&n.as_ref()) {
                    depth_in_text = depth_in_text.saturating_sub(1);
                } else if rules.para_tags.contains(&n.as_ref()) {
                    out.push('\n');
                }
            }
            Event::Text(t) if rules.all_text || depth_in_text > 0 => {
                out.push_str(&t.xml10_content());
            }
            Event::CData(t) if rules.all_text || depth_in_text > 0 => {
                out.push_str(&t.into_inner());
            }
            Event::GeneralRef(r) if rules.all_text || depth_in_text > 0 => {
                if let Ok(Some(c)) = r.resolve_char_ref() {
                    out.push(c);
                } else if let Some(s) = quick_xml::escape::resolve_predefined_entity(&r) {
                    out.push_str(s);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(tidy(&out))
}

/// Trim each line and drop blank runs.
fn tidy(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0;
    for line in s.lines() {
        let l = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if l.is_empty() {
            blank += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        out.push_str(&l);
    }
    out
}

/// Value of the first `<tag>` in an XML string (simple metadata parts).
fn simple_value(xml: &str, local: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    let mut inside = false;
    let mut val = String::new();
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) if e.local_name().as_ref() == local => inside = true,
            Event::Text(t) if inside => val.push_str(&t.xml10_content()),
            Event::GeneralRef(r) if inside => {
                if let Ok(Some(c)) = r.resolve_char_ref() {
                    val.push(c);
                } else if let Some(s) = quick_xml::escape::resolve_predefined_entity(&r) {
                    val.push_str(s);
                }
            }
            Event::End(e) if inside && e.local_name().as_ref() == local => {
                let v = val.trim().to_owned();
                return (!v.is_empty()).then_some(v);
            }
            Event::Eof => return None,
            _ => {}
        }
    }
}

fn office_summary(c: &mut Container<'_>) -> TrantorResult<DocSummary> {
    let mut s = DocSummary::default();
    if let Some(app) = c.read("docProps/app.xml")? {
        s.pages = simple_value(&app, "Pages").and_then(|v| v.parse().ok());
        s.slides = simple_value(&app, "Slides").and_then(|v| v.parse().ok());
    }
    if let Some(core) = c.read("docProps/core.xml")? {
        s.title = simple_value(&core, "title");
    }
    Ok(s)
}

pub(crate) fn docx(bytes: &[u8], limits: &Limits, cancel: &CancelToken) -> TrantorResult<Parsed> {
    let mut c = Container::open(bytes, limits)?;
    let summary = office_summary(&mut c)?;
    let body = c
        .read("word/document.xml")?
        .ok_or_else(|| TrantorError::new(ErrorKind::InvalidInput, "no word/document.xml"))?;
    cancel.check()?;
    let mut text = xml_text(&body, &WORD)?;
    // Footnotes and comments often hold searchable text too.
    for part in [
        "word/footnotes.xml",
        "word/endnotes.xml",
        "word/comments.xml",
    ] {
        if let Some(x) = c.read(part)? {
            let t = xml_text(&x, &WORD)?;
            if !t.is_empty() {
                text.push_str("\n\n");
                text.push_str(&t);
            }
        }
    }
    Ok(Parsed {
        sections: vec![Section {
            text,
            ..Section::default()
        }],
        summary,
        warnings: Vec::new(),
    })
}

/// Slide number from `ppt/slides/slideN.xml`.
fn slide_number(name: &str) -> Option<u32> {
    name.strip_prefix("ppt/slides/slide")?
        .strip_suffix(".xml")?
        .parse()
        .ok()
}

pub(crate) fn pptx(bytes: &[u8], limits: &Limits, cancel: &CancelToken) -> TrantorResult<Parsed> {
    let mut c = Container::open(bytes, limits)?;
    let mut summary = office_summary(&mut c)?;
    let mut slides: Vec<(u32, String)> = c
        .names()
        .into_iter()
        .filter_map(|n| slide_number(&n).map(|k| (k, n)))
        .collect();
    slides.sort();
    let mut sections = Vec::new();
    for (k, name) in &slides {
        cancel.check()?;
        let mut text = match c.read(name)? {
            Some(x) => xml_text(&x, &DRAWING)?,
            None => continue,
        };
        let notes = format!("ppt/notesSlides/notesSlide{k}.xml");
        if let Some(x) = c.read(&notes)? {
            let t = xml_text(&x, &DRAWING)?;
            if !t.is_empty() {
                text.push_str("\n\n");
                text.push_str(&t);
            }
        }
        sections.push(Section {
            location: Location {
                slide: Some(*k),
                ..Location::default()
            },
            text,
        });
    }
    summary.slides = summary.slides.or_else(|| u32::try_from(slides.len()).ok());
    Ok(Parsed {
        sections,
        summary,
        warnings: Vec::new(),
    })
}

pub(crate) fn odf(bytes: &[u8], limits: &Limits, presentation: bool) -> TrantorResult<Parsed> {
    let mut c = Container::open(bytes, limits)?;
    if let Some(manifest) = c.read("META-INF/manifest.xml")?
        && manifest.contains("encryption-data")
    {
        return Err(TrantorError::new(
            ErrorKind::Encrypted,
            "password-protected document",
        ));
    }
    let content = c
        .read("content.xml")?
        .ok_or_else(|| TrantorError::new(ErrorKind::InvalidInput, "no content.xml"))?;
    let mut summary = DocSummary::default();
    if let Some(meta) = c.read("meta.xml")? {
        summary.title = simple_value(&meta, "title");
        if let Some(n) = attr_value(&meta, "document-statistic", "page-count") {
            summary.pages = n.parse().ok();
        }
    }
    let sections = if presentation {
        // One section per <draw:page>.
        let mut out = Vec::new();
        for (i, page) in content.split("<draw:page ").skip(1).enumerate() {
            let body = page.split("</draw:page>").next().unwrap_or(page);
            let xml = format!("<draw:page {body}</draw:page>");
            out.push(Section {
                location: Location {
                    slide: u32::try_from(i + 1).ok(),
                    ..Location::default()
                },
                text: xml_text(&xml, &ODF).unwrap_or_default(),
            });
        }
        summary.slides = u32::try_from(out.len()).ok();
        out
    } else {
        vec![Section {
            text: xml_text(&content, &ODF)?,
            ..Section::default()
        }]
    };
    Ok(Parsed {
        sections,
        summary,
        warnings: Vec::new(),
    })
}

fn attr_value(xml: &str, element: &str, attr: &str) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event().ok()? {
            Event::Start(e) | Event::Empty(e) if e.local_name().as_ref() == element => {
                for a in e.attributes().flatten() {
                    if a.key.local_name().as_ref() == attr {
                        return Some(a.value.into_owned());
                    }
                }
            }
            Event::Eof => return None,
            _ => {}
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// Build a ZIP in memory from (name, contents) pairs.
    pub(crate) fn zip_bytes(entries: &[(&str, &str)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, body) in entries {
            w.start_file(*name, opts).expect("start");
            w.write_all(body.as_bytes()).expect("write");
        }
        w.finish().expect("finish").into_inner()
    }

    #[test]
    fn docx_paragraphs_and_metadata() {
        let doc = r#"<?xml version="1.0"?><w:document xmlns:w="w"><w:body>
            <w:p><w:r><w:t>Pump station</w:t></w:r><w:r><w:t xml:space="preserve"> telemetry &amp; alarms</w:t></w:r></w:p>
            <w:p><w:r><w:instrText>IGNORED</w:instrText><w:t>Second</w:t><w:tab/><w:t>para</w:t></w:r></w:p>
            </w:body></w:document>"#;
        let bytes = zip_bytes(&[
            ("word/document.xml", doc),
            (
                "docProps/app.xml",
                "<Properties><Pages>3</Pages><Words>9</Words></Properties>",
            ),
            (
                "docProps/core.xml",
                "<cp:coreProperties xmlns:cp='c' xmlns:dc='d'><dc:title>Ops</dc:title></cp:coreProperties>",
            ),
            ("word/vbaProject.bin", "MACRO"),
        ]);
        let p = docx(&bytes, &Limits::default(), &CancelToken::new()).expect("docx");
        assert_eq!(
            p.sections[0].text,
            "Pump station telemetry & alarms\nSecond para"
        );
        assert_eq!(p.summary.pages, Some(3));
        assert_eq!(p.summary.title.as_deref(), Some("Ops"));
    }

    #[test]
    fn pptx_slides_in_numeric_order_with_notes() {
        let slide = |t: &str| {
            format!("<p:sld xmlns:a='a' xmlns:p='p'><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:sld>")
        };
        let (s1, s2, s10) = (slide("one"), slide("two"), slide("ten"));
        let notes = slide("speaker note");
        let bytes = zip_bytes(&[
            ("ppt/slides/slide10.xml", &s10),
            ("ppt/slides/slide2.xml", &s2),
            ("ppt/slides/slide1.xml", &s1),
            ("ppt/notesSlides/notesSlide2.xml", &notes),
        ]);
        let p = pptx(&bytes, &Limits::default(), &CancelToken::new()).expect("pptx");
        let got: Vec<_> = p
            .sections
            .iter()
            .map(|s| (s.location.slide, s.text.as_str()))
            .collect();
        assert_eq!(
            got,
            vec![
                (Some(1), "one"),
                (Some(2), "two\n\nspeaker note"),
                (Some(10), "ten")
            ]
        );
        assert_eq!(p.summary.slides, Some(3));
    }

    #[test]
    fn odt_text_and_page_count() {
        let content = "<office:document-content xmlns:office='o' xmlns:text='t'><office:body><office:text>\
            <text:h>Title</text:h><text:p>Hello<text:s/>world</text:p></office:text></office:body></office:document-content>";
        let meta = "<office:document-meta xmlns:office='o' xmlns:meta='m'><office:meta>\
            <meta:document-statistic meta:page-count='2'/></office:meta></office:document-meta>";
        let bytes = zip_bytes(&[("content.xml", content), ("meta.xml", meta)]);
        let p = odf(&bytes, &Limits::default(), false).expect("odt");
        assert_eq!(p.sections[0].text, "Title\nHello world");
        assert_eq!(p.summary.pages, Some(2));
    }

    #[test]
    fn zip_bomb_entry_is_refused() {
        let big = "a".repeat(10_000);
        let bytes = zip_bytes(&[("word/document.xml", &big)]);
        let limits = Limits {
            max_zip_entry_bytes: 1000,
            ..Limits::default()
        };
        let err = docx(&bytes, &limits, &CancelToken::new()).expect_err("bomb");
        assert_eq!(err.kind, ErrorKind::LimitExceeded);
    }

    #[test]
    fn garbage_and_ole_are_rejected_cleanly() {
        let err = docx(b"not a zip", &Limits::default(), &CancelToken::new()).expect_err("bad");
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        let ole = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0, 0];
        let err = docx(&ole, &Limits::default(), &CancelToken::new()).expect_err("ole");
        assert_eq!(err.kind, ErrorKind::Encrypted);
    }
}
