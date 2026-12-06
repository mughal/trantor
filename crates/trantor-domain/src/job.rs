//! Background job DTOs (`SPEC.md` §5 `job_queue`, §6).

use crate::{FileId, JobId, RootId, Timestamp};
use serde::{Deserialize, Serialize};

/// Kind of work item. Jobs are deduplicated by (kind, target, version).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobKind {
    ScanRoot {
        root_id: RootId,
    },
    Reconcile {
        root_id: RootId,
    },
    ExtractContent {
        file_id: FileId,
        extraction_version: u32,
    },
    EmbedChunks {
        file_id: FileId,
        model_id: String,
    },
    HashFile {
        file_id: FileId,
    },
}

impl JobKind {
    /// Stable dedupe key: identity + stage + version.
    #[must_use]
    pub fn dedupe_key(&self) -> String {
        match self {
            Self::ScanRoot { root_id } => format!("scan:{root_id}"),
            Self::Reconcile { root_id } => format!("reconcile:{root_id}"),
            Self::ExtractContent {
                file_id,
                extraction_version,
            } => format!("extract:{file_id}:v{extraction_version}"),
            Self::EmbedChunks { file_id, model_id } => format!("embed:{file_id}:{model_id}"),
            Self::HashFile { file_id } => format!("hash:{file_id}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobStatus {
    Queued,
    /// Leased by a worker; lease expiry requeues it.
    Running,
    Succeeded,
    /// Failed after retries; reason recorded.
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRecord {
    pub id: JobId,
    pub kind: JobKind,
    pub status: JobStatus,
    /// Higher runs first.
    pub priority: i32,
    pub attempts: u32,
    #[serde(with = "time::serde::rfc3339::option")]
    pub lease_expires_at: Option<Timestamp>,
    pub last_error: Option<crate::TrantorError>,
    /// Opaque progress saved by the last worker, so a re-leased job resumes.
    #[serde(default)]
    pub checkpoint: Option<String>,
}

/// Number of jobs per status, for the health panel.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobCounts {
    pub queued: u64,
    pub running: u64,
    pub succeeded: u64,
    pub failed: u64,
    pub cancelled: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedupe_key_distinguishes_versions() {
        let f = FileId::new(9);
        let a = JobKind::ExtractContent {
            file_id: f,
            extraction_version: 1,
        };
        let b = JobKind::ExtractContent {
            file_id: f,
            extraction_version: 2,
        };
        assert_ne!(a.dedupe_key(), b.dedupe_key());
        assert_eq!(a.dedupe_key(), a.clone().dedupe_key());
    }
}
