//! Plain text, Markdown, CSV and `.eml`: decode bytes to UTF-8.

use crate::{Parsed, Section};

/// Decode text bytes: UTF-8 (with or without BOM), UTF-16 with BOM, else
/// Windows-1252 (the usual legacy encoding on Windows).
pub(crate) fn decode(bytes: &[u8]) -> String {
    if let Some((enc, bom)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _) = enc.decode_without_bom_handling(&bytes[bom..]);
        return text.into_owned();
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_owned(),
        Err(_) => encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned(),
    }
}

/// True if the bytes look binary (NUL bytes near the start, no UTF-16 BOM).
pub(crate) fn looks_binary(bytes: &[u8]) -> bool {
    encoding_rs::Encoding::for_bom(bytes).is_none() && bytes.iter().take(8192).any(|b| *b == 0)
}

pub(crate) fn parse(bytes: &[u8]) -> Parsed {
    if looks_binary(bytes) {
        return Parsed {
            warnings: vec!["file looks binary; no text indexed".into()],
            ..Parsed::default()
        };
    }
    let text = decode(bytes).replace("\r\n", "\n");
    Parsed {
        sections: vec![Section {
            text,
            ..Section::default()
        }],
        ..Parsed::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf8_utf16_and_cp1252() {
        assert_eq!(decode("héllo".as_bytes()), "héllo");
        assert_eq!(decode(b"\xEF\xBB\xBFbom"), "bom");
        assert_eq!(decode(b"\xFF\xFEh\x00i\x00"), "hi");
        assert_eq!(decode(b"caf\xE9"), "café");
    }

    #[test]
    fn binary_is_not_indexed() {
        let p = parse(b"MZ\x00\x00\x01binary");
        assert!(p.sections.is_empty());
        assert_eq!(p.warnings.len(), 1);
    }
}
