//! Spreadsheets (`.xlsx`, `.xlsm`, `.xlsb`, `.xls`, `.ods`) via `calamine`:
//! cell values only. Formulas are never evaluated and macros never read.

use crate::{DocSummary, Limits, Location, Parsed, Section};
use calamine::{Data, Reader, open_workbook_auto_from_rs};
use std::io::Cursor;
use trantor_domain::{CancelToken, ErrorKind, TrantorError, TrantorResult};

const OLE_MAGIC: [u8; 4] = [0xD0, 0xCF, 0x11, 0xE0];

/// Office files saved with a password are OLE containers holding an
/// `EncryptedPackage` stream (name stored as UTF-16).
fn is_encrypted_ooxml(bytes: &[u8]) -> bool {
    if !bytes.starts_with(&OLE_MAGIC) {
        return false;
    }
    let needle: Vec<u8> = "EncryptedPackage"
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    bytes.windows(needle.len()).any(|w| w == needle.as_slice())
}

pub(crate) fn parse(bytes: &[u8], limits: &Limits, cancel: &CancelToken) -> TrantorResult<Parsed> {
    if is_encrypted_ooxml(bytes) {
        return Err(TrantorError::new(
            ErrorKind::Encrypted,
            "password-protected workbook",
        ));
    }
    let mut wb = open_workbook_auto_from_rs(Cursor::new(bytes)).map_err(|e| {
        let m = e.to_string();
        if m.to_lowercase().contains("password") || m.to_lowercase().contains("encrypt") {
            TrantorError::new(ErrorKind::Encrypted, "password-protected workbook")
        } else {
            TrantorError::new(
                ErrorKind::InvalidInput,
                format!("not a readable workbook: {m}"),
            )
        }
    })?;
    let names = wb.sheet_names();
    let mut sections = Vec::new();
    let mut warnings = Vec::new();
    let mut cells = 0usize;
    for name in &names {
        cancel.check()?;
        let range = match wb.worksheet_range(name) {
            Ok(r) => r,
            Err(e) => {
                warnings.push(format!("sheet {name:?} skipped: {e}"));
                continue;
            }
        };
        let mut text = String::new();
        'rows: for row in range.rows() {
            let mut line = String::new();
            for cell in row {
                cells += 1;
                if cells > limits.max_cells {
                    warnings.push(format!("stopped after {} cells", limits.max_cells));
                    break 'rows;
                }
                let v = match cell {
                    Data::Empty => continue,
                    Data::Error(_) => continue,
                    other => other.to_string(),
                };
                let v = v.trim();
                if v.is_empty() {
                    continue;
                }
                if !line.is_empty() {
                    line.push('\t');
                }
                line.push_str(v);
            }
            if !line.is_empty() {
                text.push_str(&line);
                text.push('\n');
            }
        }
        sections.push(Section {
            location: Location {
                sheet: Some(name.clone()),
                ..Location::default()
            },
            text,
        });
        if cells > limits.max_cells {
            break;
        }
    }
    Ok(Parsed {
        sections,
        summary: DocSummary {
            sheets: names,
            ..DocSummary::default()
        },
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ooxml::tests::zip_bytes;

    fn xlsx() -> Vec<u8> {
        let ct = r#"<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/worksheets/sheet2.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
        let rels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
        let wb = r#"<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Budget" sheetId="1" r:id="rId1"/><sheet name="Notes" sheetId="2" r:id="rId2"/></sheets></workbook>"#;
        let wbrels = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/></Relationships>"#;
        let s1 = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Item</t></is></c><c r="B1" t="inlineStr"><is><t>Cost</t></is></c></row><row r="2"><c r="A2" t="inlineStr"><is><t>Valves</t></is></c><c r="B2"><v>1250</v></c></row></sheetData></worksheet>"#;
        let s2 = r#"<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>approved by board</t></is></c></row></sheetData></worksheet>"#;
        zip_bytes(&[
            ("[Content_Types].xml", ct),
            ("_rels/.rels", rels),
            ("xl/workbook.xml", wb),
            ("xl/_rels/workbook.xml.rels", wbrels),
            ("xl/worksheets/sheet1.xml", s1),
            ("xl/worksheets/sheet2.xml", s2),
        ])
    }

    #[test]
    fn xlsx_sheets_and_cells() {
        let p = parse(&xlsx(), &Limits::default(), &CancelToken::new()).expect("xlsx");
        assert_eq!(
            p.summary.sheets,
            vec!["Budget".to_owned(), "Notes".to_owned()]
        );
        assert_eq!(p.sections[0].location.sheet.as_deref(), Some("Budget"));
        assert_eq!(p.sections[0].text, "Item\tCost\nValves\t1250\n");
        assert_eq!(p.sections[1].text, "approved by board\n");
    }

    #[test]
    fn cell_limit_warns() {
        let limits = Limits {
            max_cells: 2,
            ..Limits::default()
        };
        let p = parse(&xlsx(), &limits, &CancelToken::new()).expect("xlsx");
        assert_eq!(p.warnings.len(), 1);
    }

    #[test]
    fn encrypted_package_is_detected() {
        let mut b = OLE_MAGIC.to_vec();
        b.extend("EncryptedPackage".encode_utf16().flat_map(u16::to_le_bytes));
        let err = parse(&b, &Limits::default(), &CancelToken::new()).expect_err("enc");
        assert_eq!(err.kind, ErrorKind::Encrypted);
    }
}
