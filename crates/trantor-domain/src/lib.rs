//! Shared contracts for the Trantor workspace.
//!
//! This crate owns the identifiers, DTOs, error taxonomy, event envelope and
//! port traits that every other crate builds against. It depends on no other
//! Trantor crate (see `SPEC.md` §4 boundary rules).
//!
//! Contract stability: these types are the Phase 0 contract. Changing a public
//! type here requires approval from the contracts owner and migration of all
//! consumers (see `AGENTS.md` and `docs/adr/0011-phase0-contracts.md`).

pub mod cancel;
pub mod chunk;
pub mod error;
pub mod event;
pub mod file;
pub mod ids;
pub mod job;
pub mod ports;
pub mod root;
pub mod search;

pub use cancel::CancelToken;
pub use chunk::{ChunkRecord, Provenance};
pub use error::{ErrorKind, TrantorError, TrantorResult};
pub use event::{ChangeKind, DomainEvent, EventEnvelope, EventSource, VerificationLevel};
pub use file::{
    DiscoveredFile, ExtractorStatus, FileIdentity, FileRecord, FileState, HashState, IndexStage,
};
pub use ids::{ChunkId, EventId, FileId, JobId, RootId};
pub use job::{JobCounts, JobKind, JobRecord, JobStatus};
pub use root::{
    HiddenFilePolicy, NewRoot, RootKind, RootPolicy, RootState, ScanRoot, SymlinkPolicy, VolumeInfo,
};
pub use search::{MatchKind, SearchFilters, SearchHit, SearchMode, SearchPage, SearchRequest};

/// Timestamp type used across all contracts (UTC, serialized as RFC 3339).
pub type Timestamp = time::OffsetDateTime;

/// Version of the shared contract defined by this crate. Bump on any breaking
/// change to a public DTO so persisted fixtures and IPC peers can detect it.
pub const CONTRACT_VERSION: u32 = 2;
