//! Deterministic chunking with provenance.
//!
//! Each [`Section`] (page, slide, sheet or whole body) is split on its own,
//! so a chunk never spans two pages. Chunks aim for [`TARGET_CHARS`] and
//! break at a paragraph, then a line, then a sentence, then a space. Byte
//! offsets refer to the concatenation of all sections joined by
//! [`SECTION_SEPARATOR`].

use crate::Section;
use trantor_domain::{ChunkId, ChunkRecord, FileId, Provenance};

/// Preferred chunk size in bytes (roughly 200 words).
pub const TARGET_CHARS: usize = 1200;
/// Hard maximum chunk size in bytes.
pub const MAX_CHARS: usize = 2000;
pub const SECTION_SEPARATOR: &str = "\n\n";

/// Split sections into chunks. `id` and `file_id` are placeholders (0); the
/// storage layer assigns them.
#[must_use]
pub fn chunk_sections(sections: &[Section], version: u32) -> Vec<ChunkRecord> {
    let mut out = Vec::new();
    let mut base = 0usize;
    for (i, s) in sections.iter().enumerate() {
        if i > 0 {
            base += SECTION_SEPARATOR.len();
        }
        for (start, end) in split(&s.text) {
            let text = s.text[start..end].trim();
            if text.is_empty() {
                continue;
            }
            let lead = s.text[start..end].len() - s.text[start..end].trim_start().len();
            let a = base + start + lead;
            out.push(ChunkRecord {
                id: ChunkId(0),
                file_id: FileId(0),
                extraction_version: version,
                ordinal: u32::try_from(out.len()).unwrap_or(u32::MAX),
                text: text.to_owned(),
                provenance: Provenance {
                    byte_start: a as u64,
                    byte_end: (a + text.len()) as u64,
                    page: s.location.page,
                    slide: s.location.slide,
                    sheet: s.location.sheet.clone(),
                },
            });
        }
        base += s.text.len();
    }
    out
}

/// Byte ranges of the chunks of one text.
fn split(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut start = 0;
    while start < text.len() {
        if text.len() - start <= MAX_CHARS {
            ranges.push((start, text.len()));
            break;
        }
        let window_end = floor_boundary(text, start + MAX_CHARS);
        let window = &text[start..window_end];
        let min = TARGET_CHARS / 2;
        // The search for a break starts near `min`, moved back to a char
        // boundary: slicing inside a multi-byte character (an en dash, say)
        // would panic.
        let from = floor_boundary(window, min);
        let cut = ["\n\n", "\n", ". ", "? ", "! ", "; ", " "]
            .iter()
            .find_map(|sep| {
                window[from..]
                    .rfind(sep)
                    .map(|p| from + p + sep.len())
                    // Prefer a break near the target size.
                    .filter(|p| *p >= min)
            })
            .unwrap_or(window.len());
        let end = start + cut;
        ranges.push((start, end));
        start = end;
    }
    ranges
}

fn floor_boundary(s: &str, mut i: usize) -> usize {
    i = i.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Location;

    #[test]
    fn short_sections_become_one_chunk_each_with_offsets() {
        let s = vec![
            Section {
                location: Location {
                    page: Some(1),
                    ..Location::default()
                },
                text: "  first page ".into(),
            },
            Section {
                location: Location {
                    page: Some(2),
                    ..Location::default()
                },
                text: "second".into(),
            },
        ];
        let c = chunk_sections(&s, 1);
        assert_eq!(c.len(), 2);
        let joined = s
            .iter()
            .map(|s| s.text.as_str())
            .collect::<Vec<_>>()
            .join(SECTION_SEPARATOR);
        for ch in &c {
            let (a, b) = (
                ch.provenance.byte_start as usize,
                ch.provenance.byte_end as usize,
            );
            assert_eq!(&joined[a..b], ch.text);
        }
        assert_eq!(c[1].provenance.page, Some(2));
        assert_eq!(c[1].ordinal, 1);
    }

    #[test]
    fn long_text_splits_within_limits_and_is_deterministic() {
        let para = "Pump station telemetry was reviewed. ".repeat(40);
        let text = format!("{para}\n\n{para}\n\nÿ{}", "x".repeat(5000));
        let s = vec![Section {
            text,
            ..Section::default()
        }];
        let a = chunk_sections(&s, 1);
        let b = chunk_sections(&s, 1);
        assert_eq!(a, b);
        assert!(a.len() > 3);
        assert!(a.iter().all(|c| c.text.len() <= MAX_CHARS));
    }

    #[test]
    fn multibyte_character_at_the_break_search_start_does_not_panic() {
        // Put a 3-byte en dash across byte TARGET_CHARS / 2 (as in a real PDF
        // that crashed the reader), and also try every other alignment.
        for pad in 0..4 {
            let text = format!(
                "{}{}{}",
                "a".repeat(TARGET_CHARS / 2 - 2 + pad),
                "\u{2013}".repeat(400),
                " word".repeat(400)
            );
            let s = vec![Section {
                text: text.clone(),
                ..Section::default()
            }];
            let c = chunk_sections(&s, 1);
            assert!(!c.is_empty());
            for ch in &c {
                let (a, b) = (
                    ch.provenance.byte_start as usize,
                    ch.provenance.byte_end as usize,
                );
                assert_eq!(&text[a..b], ch.text);
                assert!(ch.text.len() <= MAX_CHARS);
            }
        }
    }
}
