//! Search request/response DTOs (`SPEC.md` §8).

use crate::{ChunkId, FileId, FileState, Provenance, RootId, Timestamp};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Query mode. Hybrid is the default once vectors are ready; the app falls
/// back to the best available mode when a capability is disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SearchMode {
    /// Filename / path only (Phase 1).
    Filename,
    /// Full-text FTS5 (Phase 2).
    Keyword,
    /// Local embedding retrieval (Phase 3).
    Semantic,
    #[default]
    Hybrid,
}

/// Explicit filters. Enforced in every retrieval path (lexical and vector),
/// never only in the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SearchFilters {
    /// Restrict to these roots; empty means all approved roots.
    pub roots: Vec<RootId>,
    /// Lowercase extensions without dot.
    pub extensions: Vec<String>,
    #[serde(with = "time::serde::rfc3339::option", default)]
    pub modified_after: Option<Timestamp>,
    #[serde(with = "time::serde::rfc3339::option", default)]
    pub modified_before: Option<Timestamp>,
    pub min_size_bytes: Option<u64>,
    pub max_size_bytes: Option<u64>,
    /// Include files whose state is `Missing`/`Offline` (shown distinctly).
    pub include_non_present: bool,
}

/// A search query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRequest {
    pub query: String,
    pub mode: SearchMode,
    pub filters: SearchFilters,
    /// Zero-based offset for deterministic stable pagination.
    pub offset: u32,
    pub limit: u32,
}

impl SearchRequest {
    pub const DEFAULT_LIMIT: u32 = 50;
    pub const MAX_LIMIT: u32 = 500;

    /// A request with default mode, no filters, first page.
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            mode: SearchMode::default(),
            filters: SearchFilters::default(),
            offset: 0,
            limit: Self::DEFAULT_LIMIT,
        }
    }

    /// Validate bounds. Empty queries are rejected; limits are capped.
    pub fn validate(&self) -> crate::TrantorResult<()> {
        use crate::{ErrorKind, TrantorError};
        if self.query.trim().is_empty() {
            return Err(TrantorError::new(ErrorKind::InvalidInput, "query is empty"));
        }
        if self.limit == 0 || self.limit > Self::MAX_LIMIT {
            return Err(TrantorError::new(
                ErrorKind::InvalidInput,
                format!("limit must be 1..={}", Self::MAX_LIMIT),
            ));
        }
        Ok(())
    }
}

/// Why a hit matched. Displayed so users can judge evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    ExactFilename,
    Filename,
    Path,
    Content,
    Semantic,
    /// Words in the file's AI summary (optional LLM feature).
    Summary,
    /// The file's SHA-256 equals the hash that was searched for.
    Hash,
}

/// One search result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub file_id: FileId,
    /// The type the file's content showed ("exe"), when it differs from
    /// its extension; see [`crate::FileRecord::detected_type`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_type: Option<String>,
    pub root_id: RootId,
    pub path: PathBuf,
    pub display_path: String,
    pub file_name: String,
    #[serde(with = "time::serde::rfc3339::option")]
    pub modified_at: Option<Timestamp>,
    pub size_bytes: u64,
    pub state: FileState,
    pub match_kind: MatchKind,
    /// Relative score within this page; not comparable across queries.
    pub score: f32,
    pub chunk_id: Option<ChunkId>,
    /// Short excerpt around the match (never the whole document).
    pub excerpt: Option<String>,
    pub provenance: Option<Provenance>,
}

/// A page of results with honest coverage information.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchPage {
    pub hits: Vec<SearchHit>,
    /// Total matching hits if known cheaply.
    pub total: Option<u64>,
    /// Mode actually used (may differ from requested if a capability is off).
    pub mode_used: SearchMode,
    /// True if the index is still catching up, so results may be incomplete.
    pub index_incomplete: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    #[test]
    fn empty_query_is_invalid() {
        let err = SearchRequest::new("   ").validate().expect_err("empty");
        assert_eq!(err.kind, ErrorKind::InvalidInput);
    }

    #[test]
    fn limit_bounds_are_enforced() {
        let mut r = SearchRequest::new("budget");
        assert!(r.validate().is_ok());
        r.limit = 0;
        assert!(r.validate().is_err());
        r.limit = SearchRequest::MAX_LIMIT + 1;
        assert!(r.validate().is_err());
    }
}
