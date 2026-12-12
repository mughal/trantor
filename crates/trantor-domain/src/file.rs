//! File records and per-file index status (`SPEC.md` §2.1, §5).

use crate::{FileId, RootId, Timestamp};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Presence of a file as last observed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileState {
    Present,
    /// Not seen in the latest *successful* scan generation.
    Missing,
    /// Root volume disconnected; state unknown, do not purge.
    Offline,
    Excluded,
    Unreadable,
}

/// Furthest pipeline stage reached by a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexStage {
    Discovered,
    Metadata,
    Extracted,
    Embedded,
    Complete,
    Failed,
}

/// Outcome of content extraction. Every file has a durable status; nothing is
/// silently dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "reason", rename_all = "snake_case")]
pub enum ExtractorStatus {
    /// Waiting in the queue.
    Pending,
    /// Text extracted by the named extractor/version.
    Extracted {
        extractor: String,
        version: u32,
    },
    /// Intentionally not extracted (too large, excluded type, metadata-only).
    Skipped(String),
    Unsupported,
    Encrypted,
    Failed(String),
}

/// State of the file's content hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", content = "sha256", rename_all = "snake_case")]
pub enum HashState {
    NotHashed,
    /// Lowercase hex SHA-256.
    Hashed(String),
    /// File changed while being hashed; retry pending.
    Unstable,
}

/// Stable filesystem identity where the OS provides one (NTFS file index +
/// volume serial on Windows, inode + dev elsewhere).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileIdentity {
    pub volume_id: u64,
    pub file_index: u128,
}

/// Metadata record for every enumerated eligible file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileRecord {
    pub id: FileId,
    pub root_id: RootId,
    /// Absolute path as returned by the OS.
    pub path: PathBuf,
    /// Path relative to the root, using `/` separators, for display/search.
    pub display_path: String,
    pub identity: Option<FileIdentity>,
    pub size_bytes: u64,
    #[serde(with = "time::serde::rfc3339::option")]
    pub modified_at: Option<Timestamp>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub created_at: Option<Timestamp>,
    /// Lowercase extension without the dot, if any.
    pub extension: Option<String>,
    /// Detected MIME type (by magic bytes, not extension alone).
    pub mime: Option<String>,
    pub state: FileState,
    pub stage: IndexStage,
    pub extractor: ExtractorStatus,
    pub content_hash: HashState,
    /// Root scan generation in which this file was last seen.
    pub last_seen_generation: u64,
    /// The type the file's content showed, as an extension-like key
    /// ("exe" for a renamed program), when it differs from `extension`.
    /// Optional and additive: older contract fixtures omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_type: Option<String>,
}

/// What the enumerator knows about a file before it is persisted. The
/// storage layer resolves it to an existing [`FileRecord`] (by path, then by
/// stable identity for renames) or creates a new one and assigns the
/// [`FileId`]. Pipeline stage, extractor status and hash are owned by storage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredFile {
    /// Absolute path as returned by the OS.
    pub path: PathBuf,
    /// Path relative to the root, using `/` separators.
    pub rel_path: String,
    pub identity: Option<FileIdentity>,
    pub size_bytes: u64,
    #[serde(with = "time::serde::rfc3339::option")]
    pub modified_at: Option<Timestamp>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub created_at: Option<Timestamp>,
    /// Lowercase extension without the dot, if any.
    pub extension: Option<String>,
    pub mime: Option<String>,
    /// `Present`, or `Unreadable`/`Excluded` with a reason. `Missing` and
    /// `Offline` are never reported by a scan.
    pub state: FileState,
    /// Why the file is unreadable or metadata-only (e.g. "access denied",
    /// "sensitive name"); `None` for ordinary files.
    pub skip_reason: Option<String>,
}

impl DiscoveredFile {
    /// A present file with only path information filled in.
    pub fn new(path: impl Into<PathBuf>, rel_path: impl Into<String>) -> Self {
        let rel_path = rel_path.into();
        let extension = rel_path
            .rsplit('/')
            .next()
            .and_then(|n| n.rsplit_once('.'))
            .filter(|(stem, _)| !stem.is_empty())
            .map(|(_, e)| e.to_lowercase());
        Self {
            path: path.into(),
            rel_path,
            identity: None,
            size_bytes: 0,
            modified_at: None,
            created_at: None,
            extension,
            mime: None,
            state: FileState::Present,
            skip_reason: None,
        }
    }
}

impl FileRecord {
    /// What the file is grouped by: its detected type, else its extension.
    #[must_use]
    pub fn type_key(&self) -> Option<&str> {
        self.detected_type.as_deref().or(self.extension.as_deref())
    }

    /// File name component of `display_path`.
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.display_path
            .rsplit('/')
            .next()
            .unwrap_or(&self.display_path)
    }
}
