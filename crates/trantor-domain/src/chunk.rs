//! Extracted text chunks with provenance (`SPEC.md` §7).

use crate::{ChunkId, FileId};
use serde::{Deserialize, Serialize};

/// Where in the source document a chunk came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Provenance {
    /// UTF-8 byte range in the extracted text stream.
    pub byte_start: u64,
    pub byte_end: u64,
    pub page: Option<u32>,
    pub slide: Option<u32>,
    pub sheet: Option<String>,
}

/// A deterministic, source-aware slice of extracted text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRecord {
    pub id: ChunkId,
    pub file_id: FileId,
    /// Extractor + chunker version; embeddings are keyed on this.
    pub extraction_version: u32,
    pub ordinal: u32,
    pub text: String,
    pub provenance: Provenance,
}
