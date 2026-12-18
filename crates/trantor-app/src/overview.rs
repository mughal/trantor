//! Search results grouped the way the desktop's search panel shows them:
//! file-name matches, exact words found inside documents, and close
//! matches by meaning, each broken down by file type.
//!
//! [`crate::AppCommands::search_overview`] gives the counts (cheap: no file
//! rows), [`crate::AppCommands::search_section`] the files of one section
//! and type when the user opens it.

use crate::browse::{CategoryCounts, FileCategory};
use trantor_domain::{MatchKind, Provenance, RootId, SearchHit, SearchPage, SearchRequest};

/// One group of results in the search panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SearchSection {
    /// Every word in the file name (or its folder path).
    Names,
    /// Literal substring of an indexed passage in the desktop app.
    Content,
    /// Similar meaning (needs the optional search model). A file can be in
    /// this list and in [`Self::Content`]: each list stands on its own.
    Meaning,
    /// The search was a SHA-256 hash: files with exactly that content. The
    /// only section of such a search; not part of [`Self::ALL`].
    Hash,
}

impl SearchSection {
    pub const ALL: [Self; 3] = [Self::Names, Self::Content, Self::Meaning];

    /// Heading in the search panel.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Names => "Names & paths",
            Self::Content => "Exact text",
            Self::Meaning => "Similar meaning",
            Self::Hash => "Files with this SHA-256 hash",
        }
    }

    /// Short name for a tab ("Names", "Text", "Meaning").
    #[must_use]
    pub const fn short(self) -> &'static str {
        match self {
            Self::Names => "Names",
            Self::Content => "Exact text",
            Self::Meaning => "Meaning",
            Self::Hash => "Hash",
        }
    }

    /// Which section a hit of the combined search belongs to.
    #[must_use]
    pub const fn of_match(kind: MatchKind) -> Self {
        match kind {
            MatchKind::ExactFilename | MatchKind::Filename | MatchKind::Path => Self::Names,
            MatchKind::Content | MatchKind::Summary => Self::Content,
            MatchKind::Semantic => Self::Meaning,
            MatchKind::Hash => Self::Hash,
        }
    }
}

/// Files shown on a section's card before "Show all".
pub const TOP_FILES: usize = 4;

/// One of a section's best files, shown on its card.
#[derive(Debug, Clone, PartialEq)]
pub struct TopFile {
    pub hit: SearchHit,
    /// Exact-words section: how often the search occurs in the file.
    pub times: Option<u64>,
}

/// Counts of one section.
#[derive(Debug, Clone, PartialEq)]
pub struct SectionSummary {
    pub section: SearchSection,
    /// Matching files per type.
    pub counts: CategoryCounts,
    /// True when only the best [`SearchRequest::MAX_LIMIT`] matches were
    /// counted (search by meaning ranks, it does not count everything).
    pub capped: bool,
    /// Why this section could not be searched ("Search by meaning is off"),
    /// so the panel can say so instead of showing zero.
    pub unavailable: Option<String>,
    /// The best [`TOP_FILES`] files, best first.
    pub top: Vec<TopFile>,
    /// Code files per language, most first.
    pub languages: Vec<(String, u64)>,
}

impl SectionSummary {
    #[must_use]
    pub fn total(&self) -> u64 {
        self.counts.total()
    }
}

/// The three sections for one query.
#[derive(Debug, Clone, PartialEq)]
pub struct SearchOverview {
    pub query: String,
    pub sections: Vec<SectionSummary>,
    /// Folders are still being scanned or documents read: more may appear.
    pub index_incomplete: bool,
}

impl SearchOverview {
    #[must_use]
    pub fn section(&self, s: SearchSection) -> Option<&SectionSummary> {
        self.sections.iter().find(|x| x.section == s)
    }

    /// Files across sections (a file in two sections counts twice).
    #[must_use]
    pub fn total(&self) -> u64 {
        self.sections.iter().map(SectionSummary::total).sum()
    }
}

/// A search request for `query` within `roots` (empty = all), the most
/// rows a request may ask for.
#[must_use]
pub fn request_for(query: &str, roots: &[RootId]) -> SearchRequest {
    let mut req = SearchRequest::new(query.trim());
    req.limit = SearchRequest::MAX_LIMIT;
    req.filters.roots = roots.to_vec();
    req
}

fn category_of(h: &SearchHit) -> FileCategory {
    FileCategory::of_extension(ext_of(h).as_deref())
}

fn ext_of(h: &SearchHit) -> Option<String> {
    if let Some(t) = &h.detected_type {
        return Some(t.clone());
    }
    h.file_name
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, e)| e.to_lowercase())
}

/// Code files of one page per language, most first.
#[must_use]
pub fn hit_languages(hits: &[SearchHit]) -> Vec<(String, u64)> {
    let rows: Vec<(Option<String>, u64)> = hits.iter().map(|h| (ext_of(h), 1)).collect();
    crate::browse::language_counts(&rows)
}

/// Count hits of one page per type.
#[must_use]
pub fn count_hits(hits: &[SearchHit]) -> CategoryCounts {
    let mut c = CategoryCounts::default();
    for h in hits {
        c.add(category_of(h), 1);
    }
    c
}

/// Keep only hits of one type (`None` keeps all).
#[must_use]
pub fn keep_category(mut page: SearchPage, category: Option<FileCategory>) -> SearchPage {
    if let Some(c) = category {
        page.hits.retain(|h| category_of(h) == c);
        page.total = Some(page.hits.len() as u64);
    }
    page
}

/// Group one combined search page into sections (implementations without
/// per-section search, such as the mock).
#[must_use]
pub fn from_combined(
    query: &str,
    page: &SearchPage,
    meaning_unavailable: Option<String>,
) -> SearchOverview {
    let capped = page.total.unwrap_or(0) > page.hits.len() as u64;
    let sections = SearchSection::ALL
        .into_iter()
        .map(|s| {
            let hits: Vec<SearchHit> = page
                .hits
                .iter()
                .filter(|h| SearchSection::of_match(h.match_kind) == s)
                .cloned()
                .collect();
            SectionSummary {
                section: s,
                counts: count_hits(&hits),
                languages: hit_languages(&hits),
                capped,
                unavailable: if s == SearchSection::Meaning {
                    meaning_unavailable.clone()
                } else {
                    None
                },
                top: hits
                    .iter()
                    .take(TOP_FILES)
                    .map(|h| TopFile {
                        hit: h.clone(),
                        times: None,
                    })
                    .collect(),
            }
        })
        .collect();
    SearchOverview {
        query: query.trim().to_owned(),
        sections,
        index_incomplete: page.index_incomplete,
    }
}

/// Only the hits of one section from a combined page.
#[must_use]
pub fn section_of(mut page: SearchPage, section: SearchSection) -> SearchPage {
    page.hits
        .retain(|h| SearchSection::of_match(h.match_kind) == section);
    page.total = Some(page.hits.len() as u64);
    page
}

/// How often the words of a search occur in one document's text, for the
/// preview of an exact-words match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatchCount {
    /// Whole-query occurrences. Literal search also sets this for a single string.
    pub phrase: Option<u64>,
    /// Each word of the search and how often it occurs (the last word also
    /// as the start of a longer word, as the search itself matches it).
    pub words: Vec<(String, u64)>,
    /// Where in the document the words occur ("page 3", "sheet Q1"), in
    /// document order, without repeats.
    pub places: Vec<String>,
    /// Passages of the text that contain every word.
    pub passages: u64,
}

impl MatchCount {
    /// The headline number: phrase occurrences for a multi-word search
    /// (when the phrase occurs), else occurrences of the rarest word.
    #[must_use]
    pub fn times(&self) -> u64 {
        match self.phrase {
            Some(n) if n > 0 => n,
            _ => self.words.iter().map(|(_, n)| *n).min().unwrap_or(0),
        }
    }
}

fn tokens(s: &str) -> Vec<String> {
    s.chars()
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

fn place(p: &Provenance) -> Option<String> {
    if let Some(n) = p.page {
        Some(format!("page {n}"))
    } else if let Some(n) = p.slide {
        Some(format!("slide {n}"))
    } else {
        p.sheet.as_ref().map(|s| format!("sheet {s}"))
    }
}

/// Count non-overlapping literal occurrences in the same units as find_literal.
#[cfg(test)]
pub(crate) fn literal_matches(query: &str, passages: &[(&str, &Provenance)]) -> MatchCount {
    matches_with(query, passages, crate::TextOptions::default())
}

pub(crate) fn matches_with(
    query: &str,
    passages: &[(&str, &Provenance)],
    options: crate::TextOptions,
) -> MatchCount {
    let needle = options.key(query.trim());
    let mut out = MatchCount::default();
    let mut total = 0;
    if !needle.is_empty() {
        for (text, prov) in passages {
            let count = options.key(text).matches(&needle).count() as u64;
            if count == 0 {
                continue;
            }
            total += count;
            out.passages += 1;
            if let Some(location) = place(prov)
                && !out.places.contains(&location)
            {
                out.places.push(location);
            }
        }
    }
    out.phrase = Some(total);
    out
}

/// Count the words of `query` in a document's passages, the way the text
/// search matches them: whole words, case-insensitive, the last word also
/// as the start of a longer word.
#[must_use]
pub fn count_matches(query: &str, passages: &[(&str, &Provenance)]) -> MatchCount {
    let words = tokens(query);
    let mut out = MatchCount {
        phrase: (words.len() > 1).then_some(0),
        words: words.iter().map(|w| (w.clone(), 0)).collect(),
        ..MatchCount::default()
    };
    if words.is_empty() {
        return out;
    }
    let last = words.len() - 1;
    let hit = |i: usize, t: &str| {
        if i == last && words[i].chars().count() >= 2 {
            t.starts_with(words[i].as_str())
        } else {
            t == words[i]
        }
    };
    for (text, prov) in passages {
        let toks = tokens(text);
        let mut found = vec![0u64; words.len()];
        for t in &toks {
            for (i, f) in found.iter_mut().enumerate() {
                if hit(i, t) {
                    *f += 1;
                }
            }
        }
        if let Some(p) = out.phrase.as_mut() {
            *p += toks
                .windows(words.len())
                .filter(|w| w.iter().enumerate().all(|(i, t)| hit(i, t)))
                .count() as u64;
        }
        for (slot, n) in out.words.iter_mut().zip(&found) {
            slot.1 += n;
        }
        if found.iter().all(|n| *n > 0) {
            out.passages += 1;
        }
        if found.iter().any(|n| *n > 0)
            && let Some(pl) = place(prov)
            && !out.places.contains(&pl)
        {
            out.places.push(pl);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AppCommands, MockApp};

    #[test]
    fn mock_overview_groups_names_by_type() {
        let app = MockApp::with_sample_data();
        let o = app.search_overview("budget", &[]).expect("overview");
        assert_eq!(o.query, "budget");
        let names = o.section(SearchSection::Names).expect("names");
        assert_eq!(names.counts.sheets, 2, "missing file not counted");
        assert_eq!(names.total(), 2);
        assert_eq!(o.section(SearchSection::Content).expect("c").total(), 0);
        let meaning = o.section(SearchSection::Meaning).expect("m");
        assert!(meaning.unavailable.is_some(), "mock has no semantic search");
    }

    #[test]
    fn mock_section_lists_one_type() {
        let app = MockApp::with_sample_data();
        let sheets = app
            .search_section(
                "budget",
                &[],
                SearchSection::Names,
                Some(FileCategory::Sheets),
            )
            .expect("sheets");
        assert_eq!(sheets.hits.len(), 2);
        let docs = app
            .search_section(
                "budget",
                &[],
                SearchSection::Names,
                Some(FileCategory::Docs),
            )
            .expect("docs");
        assert!(docs.hits.is_empty());
    }

    #[test]
    fn counts_words_phrase_and_places() {
        let p1 = Provenance {
            page: Some(1),
            ..Provenance::default()
        };
        let p3 = Provenance {
            page: Some(3),
            ..Provenance::default()
        };
        let text = [
            ("The Budget plan. Budget-plan two; budgeting aside.", &p1),
            ("No match here at all.", &p1),
            ("Final budget plan approved.", &p3),
        ];
        let german = literal_matches("STRASSE", &[("Straße Straße", &p3)]);
        assert_eq!(german.times(), 2);
        assert_eq!(german.places, ["page 3"]);
        let literal = literal_matches("budget plan", &text);
        assert_eq!(literal.times(), 2);
        assert_eq!(literal.places, ["page 1", "page 3"]);
        assert_eq!(literal_matches("budget-plan", &text).times(), 1);
        assert_eq!(literal_matches("plan budget", &text).times(), 0);
        let c = count_matches("budget plan", &text);
        assert_eq!(c.phrase, Some(3));
        assert_eq!(
            c.words,
            [("budget".to_owned(), 3), ("plan".to_owned(), 3)],
            "budgeting is not the word budget"
        );
        assert_eq!(c.places, ["page 1", "page 3"]);
        assert_eq!(c.passages, 2);
        assert_eq!(c.times(), 3);
        // The last word matches as a prefix, like the search.
        let one = count_matches("budg", &text);
        assert_eq!(one.phrase, None);
        assert_eq!(one.times(), 4);
        assert_eq!(count_matches("  ", &text).times(), 0);
    }

    #[test]
    fn match_kinds_map_to_sections() {
        assert_eq!(
            SearchSection::of_match(MatchKind::Path),
            SearchSection::Names
        );
        assert_eq!(
            SearchSection::of_match(MatchKind::Summary),
            SearchSection::Content
        );
        assert_eq!(
            SearchSection::of_match(MatchKind::Semantic),
            SearchSection::Meaning
        );
    }
}
